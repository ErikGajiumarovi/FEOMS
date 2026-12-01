use crate::application::{Command, Reply, Service};
use std::sync::Arc;
use tauri::Manager;
use tauri::State;
#[cfg(desktop)]
use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub async fn execute(command: Command, service: State<'_, Arc<Service>>) -> Result<Reply, String> {
    let service = Arc::clone(&service);
    tauri::async_runtime::spawn_blocking(move || service.execute(command))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(desktop)]
#[tauri::command]
pub async fn choose_folder(app: tauri::AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .blocking_pick_folder()
            .map(|folder| {
                let path = folder.into_path().map_err(|e| e.to_string())?;
                path.into_os_string()
                    .into_string()
                    .map_err(|_| "Путь к папке должен быть в UTF-8.".to_owned())
            })
            .transpose()
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(mobile)]
#[tauri::command]
pub fn choose_folder() -> Result<Option<String>, String> {
    Err("На мобильном устройстве выберите папку Google Drive.".into())
}

#[cfg(desktop)]
#[tauri::command]
pub async fn choose_audio_files(app: tauri::AppHandle) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(files) = app
            .dialog()
            .file()
            .add_filter(
                "Аудио",
                &[
                    "mp3", "flac", "wav", "m4a", "aac", "ogg", "oga", "opus", "aiff", "aif",
                    "alac", "wv", "mka", "wma",
                ],
            )
            .blocking_pick_files()
        else {
            return Ok(Vec::new());
        };
        let mut paths = Vec::with_capacity(files.len());
        for file in files {
            let path = file.into_path().map_err(|e| e.to_string())?;
            let text = path
                .into_os_string()
                .into_string()
                .map_err(|_| "Путь к файлу должен быть в UTF-8.".to_owned())?;
            paths.push(text);
        }
        Ok(paths)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(mobile)]
#[tauri::command]
pub fn choose_audio_files() -> Result<Vec<String>, String> {
    Err("Загрузка файлов с телефона пока не поддерживается. Добавьте треки в папку FEOMS в Google Drive или с компьютера.".into())
}

// Called only after an explicit reveal in the local app window.
#[tauri::command]
pub fn agent_connection(app: tauri::AppHandle) -> Result<super::discovery::Discovery, String> {
    let dir = app.path().app_local_data_dir().map_err(|e| e.to_string())?;
    super::discovery::read(&dir).map_err(|e| e.to_string())
}
