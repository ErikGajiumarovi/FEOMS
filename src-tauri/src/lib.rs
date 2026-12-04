pub mod application;
pub mod domain;
mod infrastructure;
mod presentation;
mod search;

use application::{playback::PlaybackMonitor, BackgroundSync, Service};
use infrastructure::audio::AudioEngine;
pub use infrastructure::database::DeviceDatabase;
use presentation::{agent, desktop};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::{Emitter, Manager};

const INITIAL_SYNC_DELAY: Duration = Duration::from_secs(2);
const BACKGROUND_SYNC_INTERVAL: Duration = Duration::from_secs(60);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(400);

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(any(target_os = "macos", windows))]
    infrastructure::local_files::prevent_cloud_downloads()
        .expect("Не удалось включить локальный режим файлов.");
    let builder = tauri::Builder::default();
    #[cfg(mobile)]
    let builder = builder.plugin(tauri_plugin_drive_native::init());
    builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .setup(|app| {
            let dir = app.path().app_local_data_dir()?;
            let Some(lock) = infrastructure::local_files::instance_lock(&dir)? else {
                std::process::exit(0);
            };
            app.manage(lock);
            #[cfg(target_os = "ios")]
            tauri_plugin_drive_native::exclude_from_backup(&dir)?;
            #[cfg(desktop)]
            let auth: Arc<dyn application::drive::DriveAuth> =
                Arc::new(infrastructure::desktop_auth::DesktopAuth::new(dir.clone()));
            #[cfg(mobile)]
            let auth: Arc<dyn application::drive::DriveAuth> = Arc::new(
                infrastructure::mobile_auth::MobileAuth(app.handle().clone()),
            );
            let window = app.handle().clone();
            let drive = application::drive::Drive {
                remote: Box::new(infrastructure::drive::GoogleDrive::new(
                    dir.join("drive"),
                    auth.clone(),
                    move |page| {
                        let _ = window.emit_to("main", "drive-downloads-started", &page);
                    },
                )),
                auth,
            };
            let database = DeviceDatabase::open(&dir).map_err(std::io::Error::other)?;
            let media = Arc::new(infrastructure::media::PlatformMediaInspector::new(
                database.profile_dir().to_path_buf(),
                database.database_path(),
            ));
            let service = Arc::new(
                Service::with_stores(
                    Box::new(database.clone()),
                    Box::new(AudioEngine::new()),
                    Some(drive),
                    Arc::new(database.clone()),
                    Arc::new(database.clone()),
                )
                .map_err(std::io::Error::other)?
                .with_media_inspector(media)
                .with_personal_sync(Arc::new(database)),
            );
            #[cfg(target_os = "macos")]
            let controls = presentation::macos_media::connect;
            #[cfg(not(target_os = "macos"))]
            let controls = |_| |_| {};
            let playback = service
                .start_playback_monitor(controls)
                .map_err(std::io::Error::other)?;
            let background =
                service.start_background_sync(INITIAL_SYNC_DELAY, BACKGROUND_SYNC_INTERVAL)?;
            let server = agent::start(service.clone(), &dir).map_err(std::io::Error::other)?;
            app.manage(service);
            app.manage(Mutex::new(Some(playback)));
            app.manage(Mutex::new(Some(background)));
            app.manage(Mutex::new(Some(server)));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            desktop::choose_audio_files,
            desktop::pick_m3u_file,
            desktop::save_playlist_m3u,
            presentation::agent_setup::copy_agent_setup,
            desktop::execute
        ])
        .build(tauri::generate_context!())
        .expect("Не удалось запустить FEOMS")
        .run(|app, event| match event {
            #[cfg(mobile)]
            tauri::RunEvent::WindowEvent {
                event: tauri::WindowEvent::Resumed,
                ..
            } => {
                if let Some(service) = app.try_state::<Arc<Service>>() {
                    service.nudge_background_sync();
                }
            }
            tauri::RunEvent::Exit => {
                if let Some(background) = app.try_state::<Mutex<Option<BackgroundSync>>>() {
                    if let Ok(mut handle) = background.lock() {
                        if let Some(mut worker) = handle.take() {
                            worker.shutdown(SHUTDOWN_TIMEOUT);
                        }
                    }
                }
                if let Some(server) = app.try_state::<Mutex<Option<agent::AgentServer>>>() {
                    if let Ok(mut handle) = server.lock() {
                        handle.take();
                    }
                }
                if let Some(monitor) = app.try_state::<Mutex<Option<PlaybackMonitor>>>() {
                    if let Ok(mut handle) = monitor.lock() {
                        if let Some(mut worker) = handle.take() {
                            worker.shutdown();
                        }
                    }
                }
            }
            _ => {}
        });
}
