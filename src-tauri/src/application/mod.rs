pub mod drive;
pub mod listening;
pub mod playback;
pub mod ports;

use crate::domain::{DriveFolder, Library, Phase, Playback};
use drive::{AuthStatus, Drive, DriveItem, DriveStatus, SyncMode, SyncResult, UploadReport};
use listening::{ListeningHistory, ListeningStore};
use playback::Transport;
use ports::{Audio, Collection};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    IsMobile,
    DriveStatus,
    DriveCheck,
    DriveConnect,
    DriveDisconnect,
    DriveFolders {
        parent: String,
    },
    DriveEnsureFolder,
    DriveUpload {
        paths: Vec<PathBuf>,
    },
    DriveSync {
        folder: Option<String>,
    },
    Library,
    Revision,
    SetFolder {
        path: PathBuf,
    },
    Refresh,
    State,
    Play {
        id: String,
    },
    Pause,
    Resume,
    TogglePlayback,
    Stop,
    Next,
    Previous,
    Seek {
        position_secs: f64,
    },
    ListeningHistory {
        offset: Option<u32>,
        limit: Option<u32>,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum Reply {
    Scheduled(bool),
    IsMobile(bool),
    DriveStatus(DriveStatus),
    AuthStatus(AuthStatus),
    Folder(DriveItem),
    Folders(Vec<DriveItem>),
    Upload(UploadReport),
    Library(Arc<Library>),
    Revision(u64),
    Playback(Playback),
    ListeningHistory(ListeningHistory),
}

struct Session {
    library: Arc<Library>,
    audio: Box<dyn Audio>,
    /// Root directory currently opened by `audio`, kept from pruning while active.
    playing_root: Option<PathBuf>,
    transport: Transport,
    revision: u64,
}

#[derive(Default)]
struct SyncTelemetry {
    busy: bool,
    syncing: bool,
    last_synced_at: Option<u64>,
    last_sync_error: Option<String>,
}

#[derive(Default)]
struct SyncWake {
    stop: bool,
    nudge: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ActiveSource {
    Unset,
    Local(PathBuf),
    Drive { folder_id: String, root: PathBuf },
}

pub struct BackgroundSync {
    service: Arc<Service>,
    worker: Option<JoinHandle<()>>,
}

impl BackgroundSync {
    pub fn shutdown(&mut self, timeout: Duration) {
        self.service.cancel.store(true, Ordering::Release);
        if let Ok(mut wake) = self.service.wake.0.lock() {
            wake.stop = true;
            self.service.wake.1.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let deadline = Instant::now() + timeout;
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(15));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for BackgroundSync {
    fn drop(&mut self) {
        self.shutdown(Duration::from_millis(400));
    }
}

struct TelemetryGuard<'a> {
    telemetry: &'a Mutex<SyncTelemetry>,
    busy: bool,
    syncing: bool,
}

impl<'a> TelemetryGuard<'a> {
    fn enter(telemetry: &'a Mutex<SyncTelemetry>, busy: bool, syncing: bool) -> Self {
        if let Ok(mut state) = telemetry.lock() {
            if busy {
                state.busy = true;
            }
            if syncing {
                state.syncing = true;
            }
        }
        Self {
            telemetry,
            busy,
            syncing,
        }
    }
}

impl Drop for TelemetryGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.telemetry.lock() {
            if self.busy {
                state.busy = false;
            }
            if self.syncing {
                state.syncing = false;
            }
        }
    }
}

pub struct Service {
    collection: Box<dyn Collection>,
    history: Arc<dyn ListeningStore>,
    session: Mutex<Session>,
    scan_lock: Mutex<()>,
    drive: Option<Drive>,
    drive_action: Mutex<()>,
    telemetry: Mutex<SyncTelemetry>,
    cancel: Arc<AtomicBool>,
    wake: (Mutex<SyncWake>, Condvar),
}

fn lock<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>, String> {
    mutex
        .lock()
        .map_err(|_| "Сбой состояния плеера. Перезапустите FEOMS.".into())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn active_source_of(library: &Library) -> ActiveSource {
    if let (Some(drive), Some(root)) = (&library.drive, &library.folder) {
        ActiveSource::Drive {
            folder_id: drive.id.clone(),
            root: root.clone(),
        }
    } else if let Some(path) = &library.folder {
        ActiveSource::Local(path.clone())
    } else {
        ActiveSource::Unset
    }
}

impl Service {
    #[cfg(test)]
    pub fn new(
        collection: Box<dyn Collection>,
        audio: Box<dyn Audio>,
        drive: Option<Drive>,
    ) -> Result<Self, String> {
        Self::with_history(
            collection,
            audio,
            drive,
            Arc::new(playback::NoListeningStore),
        )
    }

    pub fn with_history(
        collection: Box<dyn Collection>,
        audio: Box<dyn Audio>,
        drive: Option<Drive>,
        history: Arc<dyn ListeningStore>,
    ) -> Result<Self, String> {
        let library = Arc::new(collection.load()?);
        Ok(Self {
            collection,
            history,
            session: Mutex::new(Session {
                library,
                audio,
                playing_root: None,
                transport: Transport::default(),
                revision: 0,
            }),
            scan_lock: Mutex::new(()),
            drive,
            drive_action: Mutex::new(()),
            telemetry: Mutex::new(SyncTelemetry::default()),
            cancel: Arc::new(AtomicBool::new(false)),
            wake: (Mutex::new(SyncWake::default()), Condvar::new()),
        })
    }

    pub fn start_background_sync(
        self: &Arc<Self>,
        initial_delay: Duration,
        interval: Duration,
    ) -> std::io::Result<BackgroundSync> {
        let worker_service = Arc::clone(self);
        let worker = thread::Builder::new()
            .name("feoms-drive-sync".into())
            .spawn(move || worker_service.background_loop(initial_delay, interval))?;
        Ok(BackgroundSync {
            service: Arc::clone(self),
            worker: Some(worker),
        })
    }

    pub fn nudge_background_sync(&self) {
        if let Ok(mut wake) = self.wake.0.lock() {
            wake.nudge = true;
            self.wake.1.notify_all();
        }
    }

    fn background_loop(&self, initial_delay: Duration, interval: Duration) {
        if self.wait_for_tick(initial_delay) {
            return;
        }
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return;
            }
            self.run_background_tick();
            if self.wait_for_tick(interval) {
                return;
            }
        }
    }

    fn wait_for_tick(&self, duration: Duration) -> bool {
        let Ok(mut wake) = self.wake.0.lock() else {
            return true;
        };
        if wake.stop {
            return true;
        }
        if wake.nudge {
            wake.nudge = false;
            return false;
        }
        let deadline = Instant::now() + duration;
        while !wake.stop && !wake.nudge {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let Ok((next, timeout)) = self.wake.1.wait_timeout(wake, remaining) else {
                return true;
            };
            wake = next;
            if timeout.timed_out() {
                break;
            }
        }
        let stop = wake.stop;
        wake.nudge = false;
        stop
    }

    /// Public helper so tests can drive a single background sync pass deterministically.
    pub fn run_background_tick(&self) {
        if self.cancel.load(Ordering::Acquire) {
            return;
        }
        let Ok(drive) = self.drive() else {
            return;
        };
        // Preserve a wake-up received during consent or a foreground transfer.
        // Only this worker waits; UI and agent commands retain their try-lock behavior.
        let Ok(_action) = self.drive_action.lock() else {
            return;
        };
        if self.cancel.load(Ordering::Acquire) {
            return;
        }
        let Ok(auth) = drive.auth.status() else {
            return;
        };
        if !auth.connected || auth.needs_reconnect {
            return;
        }
        let source = match lock(&self.session) {
            Ok(session) => active_source_of(&session.library),
            Err(_) => return,
        };
        // While a local folder is selected, reconcile the dedicated Drive cache
        // without publishing it over the active library.
        let target_folder = match source {
            ActiveSource::Local(_) => None,
            ActiveSource::Drive { folder_id, root } => {
                match drive.remote.account_matches(&root) {
                    Ok(true) => Some(folder_id),
                    // Account switched (A -> B): keep A's offline library playable until B's
                    // dedicated FEOMS folder publishes cleanly.
                    Ok(false) => None,
                    Err(err) => {
                        self.record_sync_error(err);
                        return;
                    }
                }
            }
            ActiveSource::Unset => None,
        };
        let _guard = TelemetryGuard::enter(&self.telemetry, false, true);
        let (folder_id, account_switched) = match target_folder {
            Some(id) => (id, false),
            None => match drive.remote.ensure_writable_folder() {
                Ok(item) => (item.id, true),
                Err(err) => {
                    self.record_sync_error(err);
                    return;
                }
            },
        };
        if let Err(err) =
            self.sync_drive_locked(folder_id, SyncMode::Background, None, account_switched)
        {
            self.record_sync_error(err);
        }
    }

    pub fn execute(&self, command: Command) -> Result<Reply, String> {
        match command {
            Command::IsMobile => Ok(Reply::IsMobile(cfg!(mobile))),
            Command::DriveCheck => {
                self.nudge_background_sync();
                Ok(Reply::Scheduled(true))
            }
            Command::DriveStatus => {
                let drive = self.drive()?;
                let auth = drive.auth.status()?;
                let folder = lock(&self.session)?.library.drive.clone();
                let writable = drive.remote.writable_folder();
                let telemetry = lock(&self.telemetry)?;
                Ok(Reply::DriveStatus(DriveStatus {
                    auth,
                    folder_id: folder.as_ref().map(|f| f.id.clone()),
                    folder_name: folder.map(|f| f.name),
                    writable_folder_id: writable.as_ref().map(|f| f.id.clone()),
                    writable_folder_name: writable.map(|f| f.name),
                    busy: telemetry.busy,
                    syncing: telemetry.syncing,
                    last_synced_at: telemetry.last_synced_at,
                    last_sync_error: telemetry.last_sync_error.clone(),
                    mobile: cfg!(mobile),
                }))
            }
            Command::DriveConnect | Command::DriveDisconnect => {
                let action = self.begin_drive_action()?;
                let guard = TelemetryGuard::enter(&self.telemetry, true, false);
                let auth = &self.drive()?.auth;
                let connecting = matches!(command, Command::DriveConnect);
                let state = if connecting {
                    let status = auth.connect()?;
                    if status.connected {
                        self.clear_sync_error();
                    }
                    status
                } else {
                    let status = auth.disconnect()?;
                    self.drive()?.remote.on_disconnect();
                    self.clear_sync_error();
                    status
                };
                drop(guard);
                drop(action);
                if connecting && state.connected {
                    self.nudge_background_sync();
                }
                Ok(Reply::AuthStatus(state))
            }
            Command::DriveFolders { parent } => {
                let _action = self.begin_drive_action()?;
                let _guard = TelemetryGuard::enter(&self.telemetry, true, false);
                Ok(Reply::Folders(self.drive()?.remote.folders(&parent)?))
            }
            Command::DriveEnsureFolder => {
                let _action = self.begin_drive_action()?;
                let _guard = TelemetryGuard::enter(&self.telemetry, true, true);
                let previous = active_source_of(&lock(&self.session)?.library);
                let item = self.drive()?.remote.ensure_writable_folder()?;
                self.sync_drive_locked(item.id.clone(), SyncMode::Full, Some(&previous), true)?;
                Ok(Reply::Folder(item))
            }
            Command::DriveUpload { paths } => {
                if paths.is_empty() {
                    return Err("Выберите аудиофайлы для загрузки в Google Drive.".into());
                }
                let _action = self.begin_drive_action()?;
                let _guard = TelemetryGuard::enter(&self.telemetry, true, true);
                let mut report = self.drive()?.remote.upload(&paths, &self.cancel)?;
                if !report.uploaded.is_empty() {
                    let source = active_source_of(&lock(&self.session)?.library);
                    let try_publish = match &source {
                        ActiveSource::Unset => true,
                        ActiveSource::Drive { folder_id, .. } => *folder_id == report.folder_id,
                        ActiveSource::Local(_) => false,
                    };
                    if try_publish {
                        match self.sync_drive_locked(
                            report.folder_id.clone(),
                            SyncMode::Full,
                            None,
                            false,
                        ) {
                            Ok((_, published)) => {
                                report.synced = true;
                                report.published_to_library = published;
                            }
                            Err(err) => {
                                self.record_sync_error(err.clone());
                                report.sync_error = Some(err);
                            }
                        }
                    } else {
                        // Keep the desktop user's active local library untouched while still caching
                        // the uploaded files in Drive's private cache (reusing its committed baseline).
                        match self.drive()?.remote.sync(
                            &report.folder_id,
                            None,
                            SyncMode::Full,
                            &self.cancel,
                        ) {
                            Ok(snapshot) => {
                                let keep = self.active_playing_roots();
                                match self.drive()?.remote.published(
                                    &snapshot.root,
                                    &keep,
                                    snapshot.commit_cursor.as_deref(),
                                ) {
                                    Ok(()) => {
                                        report.synced = true;
                                        report.published_to_library = false;
                                    }
                                    Err(err) => {
                                        report.synced = false;
                                        report.published_to_library = false;
                                        report.sync_error = Some(err);
                                    }
                                }
                            }
                            Err(err) => {
                                report.sync_error = Some(err);
                            }
                        }
                    }
                }
                Ok(Reply::Upload(report))
            }
            Command::DriveSync { folder } => {
                let _action = self.begin_drive_action()?;
                let _guard = TelemetryGuard::enter(&self.telemetry, true, true);
                let previous = active_source_of(&lock(&self.session)?.library);
                let target = match folder {
                    Some(id) => id,
                    None => match &previous {
                        ActiveSource::Drive { folder_id, root }
                            if self.drive()?.remote.account_matches(root)? =>
                        {
                            folder_id.clone()
                        }
                        _ => self.drive()?.remote.ensure_writable_folder()?.id,
                    },
                };
                self.sync_drive_locked(target, SyncMode::Full, Some(&previous), true)
                    .map(|(reply, _)| reply)
            }
            Command::SetFolder { .. } if cfg!(mobile) => {
                Err("На мобильном устройстве выберите музыку в Google Drive.".into())
            }
            Command::SetFolder { path } => self.reindex(Some(path)),
            Command::Refresh => self.reindex(None),
            Command::Library => Ok(Reply::Library(Arc::clone(&lock(&self.session)?.library))),
            Command::Revision => Ok(Reply::Revision(lock(&self.session)?.revision)),
            Command::ListeningHistory { offset, limit } => self
                .history
                .history(offset.unwrap_or(0), limit.unwrap_or(50).clamp(1, 200))
                .map(Reply::ListeningHistory),
            Command::State
            | Command::Play { .. }
            | Command::Pause
            | Command::TogglePlayback
            | Command::Resume
            | Command::Stop
            | Command::Next
            | Command::Previous
            | Command::Seek { .. } => self.playback_command(command),
        }
    }

    fn drive(&self) -> Result<&Drive, String> {
        self.drive
            .as_ref()
            .ok_or_else(|| "Google Drive недоступен.".into())
    }

    fn begin_drive_action(&self) -> Result<MutexGuard<'_, ()>, String> {
        self.drive_action
            .try_lock()
            .map_err(|_| "Дождитесь завершения операции Google Drive.".into())
    }

    fn active_playing_roots(&self) -> Vec<PathBuf> {
        let Ok(mut session) = self.session.lock() else {
            return Vec::new();
        };
        let phase = session.audio.state().phase;
        if matches!(phase, Phase::Playing | Phase::Paused) {
            session.playing_root.iter().cloned().collect()
        } else {
            Vec::new()
        }
    }

    fn record_sync_success(&self) {
        if let Ok(mut telemetry) = self.telemetry.lock() {
            telemetry.last_synced_at = Some(now_unix());
            telemetry.last_sync_error = None;
        }
    }

    fn record_sync_error(&self, error: String) {
        if let Ok(mut telemetry) = self.telemetry.lock() {
            telemetry.last_sync_error = Some(error);
        }
    }

    fn clear_sync_error(&self) {
        if let Ok(mut telemetry) = self.telemetry.lock() {
            telemetry.last_sync_error = None;
        }
    }

    /// Runs Drive diff sync while caller already holds `drive_action`.
    /// Network work executes outside `scan_lock` and `session`; source ownership is
    /// re-verified under `scan_lock` before publishing so an explicit local switch
    /// made during a background or follow-up transfer is never clobbered.
    /// Returns `(reply, published_to_library)`.
    fn sync_drive_locked(
        &self,
        folder: String,
        mode: SyncMode,
        explicitly_selected_from: Option<&ActiveSource>,
        allow_switch_drive_folder: bool,
    ) -> Result<(Reply, bool), String> {
        let initial_source = active_source_of(&lock(&self.session)?.library);
        let published_root = match &initial_source {
            ActiveSource::Drive { folder_id, root } if *folder_id == folder => Some(root.clone()),
            _ => None,
        };

        let snapshot: SyncResult =
            self.drive()?
                .remote
                .sync(&folder, published_root.as_deref(), mode, &self.cancel)?;

        let _scan = lock(&self.scan_lock)?;
        let current_source = active_source_of(&lock(&self.session)?.library);
        let compatible = match &current_source {
            ActiveSource::Unset => true,
            ActiveSource::Drive { folder_id, .. } => {
                *folder_id == snapshot.folder_id || allow_switch_drive_folder
            }
            ActiveSource::Local(_) => explicitly_selected_from == Some(&current_source),
        };
        if !compatible {
            // User switched sources while this sync was in flight; commit the Drive cache
            // baseline without overwriting the active library.
            let keep = self.active_playing_roots();
            self.drive()?.remote.published(
                &snapshot.root,
                &keep,
                snapshot.commit_cursor.as_deref(),
            )?;
            self.record_sync_success();
            return Ok((
                Reply::Library(Arc::clone(&lock(&self.session)?.library)),
                false,
            ));
        }

        // Fast no-op path: same published generation and zero Drive diff.
        if !snapshot.changed
            && matches!(
                &current_source,
                ActiveSource::Drive { folder_id, root }
                    if *folder_id == snapshot.folder_id && *root == snapshot.root
            )
        {
            let keep = self.active_playing_roots();
            self.drive()?.remote.published(
                &snapshot.root,
                &keep,
                snapshot.commit_cursor.as_deref(),
            )?;
            self.record_sync_success();
            return Ok((
                Reply::Library(Arc::clone(&lock(&self.session)?.library)),
                true,
            ));
        }

        let mut library = self.collection.scan(&snapshot.root)?;
        library.drive = Some(DriveFolder {
            id: snapshot.folder_id,
            name: snapshot.folder_name,
            downloaded: snapshot.downloaded,
            reused: snapshot.reused,
            removed: snapshot.removed,
        });
        let reply = self.publish(library)?;
        let keep = self.active_playing_roots();
        self.drive()?
            .remote
            .published(&snapshot.root, &keep, snapshot.commit_cursor.as_deref())?;
        self.record_sync_success();
        Ok((reply, true))
    }

    fn reindex(&self, requested: Option<PathBuf>) -> Result<Reply, String> {
        // Serialize folder changes, but keep transport controls available during a scan.
        let _scan = lock(&self.scan_lock)?;
        let folder = match requested {
            Some(path) => path,
            None => lock(&self.session)?
                .library
                .folder
                .clone()
                .ok_or("Выберите папку с музыкой.")?,
        };
        let mut library = self.collection.scan(&folder)?;
        {
            let session = lock(&self.session)?;
            if session.library.folder == library.folder {
                library.drive = session.library.drive.clone();
            }
        }
        self.publish(library)
    }

    fn publish(&self, library: Library) -> Result<Reply, String> {
        // Persist index before mutating session or stopping playback so a failed save
        // leaves the previous library and playback intact.
        self.collection.save(&library)?;

        let mut session = lock(&self.session)?;
        let (playback, finished) = session.sample_playback(false);
        let current = finished.as_deref().or(playback.track_id.as_deref());
        let mut keep_playback = true;
        if let Some(current) = current {
            let before = session.library.tracks.iter().find(|t| t.id == current);
            let after = library.tracks.iter().find(|t| t.id == current);
            let same_content = match (before, after) {
                (Some(old_track), Some(new_track)) if old_track == new_track => {
                    if session.library.folder == library.folder {
                        session.library.drive.as_ref().map(|drive| &drive.id)
                            == library.drive.as_ref().map(|drive| &drive.id)
                    } else if let (
                        Some(old_drive),
                        Some(new_drive),
                        Some(old_root),
                        Some(new_root),
                        Some(drive),
                    ) = (
                        &session.library.drive,
                        &library.drive,
                        &session.library.folder,
                        &library.folder,
                        &self.drive,
                    ) {
                        old_drive.id == new_drive.id
                            && drive
                                .remote
                                .track_identity(old_root, current)
                                .zip(drive.remote.track_identity(new_root, current))
                                .is_some_and(|(a, b)| a == b)
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if !same_content {
                keep_playback = false;
                // The new index is already persisted on disk; keep the in-memory session
                // consistent with disk even if stopping the audio backend reports an error.
                let _ = session.stop_playback();
                session.finish_listening();
            }
        }
        session.library = Arc::new(library);
        session.revision += 1;
        if keep_playback {
            self.advance_after_finish(&mut session, playback, finished);
        }
        self.checkpoint_playback(&mut session, Instant::now(), true);
        Ok(Reply::Library(Arc::clone(&session.library)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::drive::{DriveAuth, DriveRemote, UploadedTrack};
    use crate::domain::Track;
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::atomic::AtomicUsize;

    struct FakeAuth(AuthStatus);

    impl DriveAuth for FakeAuth {
        fn status(&self) -> Result<AuthStatus, String> {
            Ok(self.0)
        }
        fn connect(&self) -> Result<AuthStatus, String> {
            Ok(self.0)
        }
        fn disconnect(&self) -> Result<AuthStatus, String> {
            Ok(AuthStatus {
                configured: self.0.configured,
                connected: false,
                needs_reconnect: false,
            })
        }
        fn token(&self) -> Result<String, String> {
            Ok("token".into())
        }
        fn invalidate(&self) {}
    }

    #[derive(Default)]
    struct FakeAudio {
        state: Playback,
        stops: usize,
    }

    impl Audio for FakeAudio {
        fn play(&mut self, id: &str, _: &Path) -> Result<(), String> {
            self.state = Playback {
                track_id: Some(id.to_owned()),
                phase: Phase::Playing,
                position_secs: 1.5,
                error: None,
            };
            Ok(())
        }
        fn pause(&mut self) -> Result<(), String> {
            self.state.phase = Phase::Paused;
            Ok(())
        }
        fn resume(&mut self) -> Result<(), String> {
            self.state.phase = Phase::Playing;
            Ok(())
        }
        fn stop(&mut self) -> Result<(), String> {
            self.stops += 1;
            self.state = Playback::default();
            Ok(())
        }
        fn state(&mut self) -> Playback {
            self.state.clone()
        }
    }

    struct FakeCollection {
        initial: Library,
        scans: Arc<AtomicUsize>,
        fail_save: Arc<AtomicBool>,
        tracks_by_root: Arc<Mutex<HashMap<PathBuf, Vec<Track>>>>,
    }

    impl Collection for FakeCollection {
        fn load(&self) -> Result<Library, String> {
            Ok(self.initial.clone())
        }
        fn scan(&self, folder: &Path) -> Result<Library, String> {
            self.scans.fetch_add(1, Ordering::SeqCst);
            let tracks = self
                .tracks_by_root
                .lock()
                .unwrap()
                .get(folder)
                .cloned()
                .unwrap_or_default();
            Ok(Library {
                drive: None,
                folder: Some(folder.to_path_buf()),
                tracks,
                skipped: 0,
            })
        }
        fn save(&self, _: &Library) -> Result<(), String> {
            if self.fail_save.load(Ordering::SeqCst) {
                return Err("disk full".into());
            }
            Ok(())
        }
        fn resolve(&self, folder: &Path, id: &str) -> Result<PathBuf, String> {
            Ok(folder.join(id))
        }
    }

    type TrackIdentityMap = HashMap<(PathBuf, String), (String, String)>;
    type PublishedCall = (PathBuf, Vec<PathBuf>, Option<String>);

    struct FakeRemote {
        next_sync: Arc<Mutex<Option<SyncResult>>>,
        synced_folders: Arc<Mutex<Vec<String>>>,
        account_matches_value: Arc<AtomicBool>,
        fail_published: Arc<AtomicBool>,
        identities: Arc<Mutex<TrackIdentityMap>>,
        published_calls: Arc<Mutex<Vec<PublishedCall>>>,
        upload_report: Arc<Mutex<Option<UploadReport>>>,
    }

    impl FakeRemote {
        fn new(
            next_sync: Arc<Mutex<Option<SyncResult>>>,
            identities: Arc<Mutex<TrackIdentityMap>>,
            published_calls: Arc<Mutex<Vec<PublishedCall>>>,
            upload_report: Arc<Mutex<Option<UploadReport>>>,
        ) -> Self {
            Self {
                next_sync,
                synced_folders: Arc::new(Mutex::new(Vec::new())),
                account_matches_value: Arc::new(AtomicBool::new(true)),
                fail_published: Arc::new(AtomicBool::new(false)),
                identities,
                published_calls,
                upload_report,
            }
        }
    }

    impl DriveRemote for FakeRemote {
        fn folders(&self, _: &str) -> Result<Vec<DriveItem>, String> {
            Ok(vec![])
        }
        fn ensure_writable_folder(&self) -> Result<DriveItem, String> {
            Ok(DriveItem {
                id: "feoms-id".into(),
                name: "FEOMS".into(),
            })
        }
        fn writable_folder(&self) -> Option<DriveItem> {
            Some(DriveItem {
                id: "feoms-id".into(),
                name: "FEOMS".into(),
            })
        }
        fn upload(&self, _: &[PathBuf], _: &AtomicBool) -> Result<UploadReport, String> {
            self.upload_report
                .lock()
                .unwrap()
                .take()
                .ok_or_else(|| "no upload".into())
        }
        fn sync(
            &self,
            folder: &str,
            _: Option<&Path>,
            _: SyncMode,
            _: &AtomicBool,
        ) -> Result<SyncResult, String> {
            self.synced_folders.lock().unwrap().push(folder.to_owned());
            self.next_sync
                .lock()
                .unwrap()
                .take()
                .ok_or_else(|| "no sync".into())
        }
        fn published(
            &self,
            root: &Path,
            keep_roots: &[PathBuf],
            cursor: Option<&str>,
        ) -> Result<(), String> {
            if self.fail_published.load(Ordering::SeqCst) {
                return Err("commit marker write failed".into());
            }
            self.published_calls.lock().unwrap().push((
                root.to_path_buf(),
                keep_roots.to_vec(),
                cursor.map(str::to_owned),
            ));
            Ok(())
        }
        fn account_matches(&self, _: &Path) -> Result<bool, String> {
            Ok(self.account_matches_value.load(Ordering::SeqCst))
        }
        fn track_identity(&self, root: &Path, track_id: &str) -> Option<(String, String)> {
            self.identities
                .lock()
                .unwrap()
                .get(&(root.to_path_buf(), track_id.to_owned()))
                .cloned()
        }
    }

    fn track(id: &str, title: &str) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artist: None,
            album: None,
            codec: "flac".into(),
            sample_rate_hz: Some(96000),
            bitrate_bps: Some(1_000_000),
            bitrate_estimated: false,
            bit_depth: Some(24),
            channels: Some(2),
            duration_secs: Some(120.0),
        }
    }

    #[test]
    fn online_wake_survives_a_foreground_drive_action() {
        let root = PathBuf::from("/tmp/feoms-reconnected");
        let snapshot = SyncResult {
            root: root.clone(),
            folder_id: "feoms-id".into(),
            folder_name: "FEOMS".into(),
            downloaded: 1,
            reused: 0,
            removed: 0,
            changed: true,
            commit_cursor: None,
        };
        let service = Arc::new(
            Service::new(
                Box::new(FakeCollection {
                    initial: Library::default(),
                    scans: Arc::default(),
                    fail_save: Arc::default(),
                    tracks_by_root: Arc::new(Mutex::new(HashMap::from([(
                        root,
                        vec![track("t", "Song")],
                    )]))),
                }),
                Box::new(FakeAudio::default()),
                Some(Drive {
                    auth: Arc::new(FakeAuth(AuthStatus {
                        configured: true,
                        connected: true,
                        needs_reconnect: false,
                    })),
                    remote: Box::new(FakeRemote::new(
                        Arc::new(Mutex::new(Some(snapshot))),
                        Arc::default(),
                        Arc::default(),
                        Arc::default(),
                    )),
                }),
            )
            .unwrap(),
        );
        let action = service.begin_drive_action().unwrap();
        let interval = Duration::from_secs(600);
        let mut worker = service.start_background_sync(interval, interval).unwrap();
        service.execute(Command::DriveCheck).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        // Wait until the worker consumes the signal while the foreground action is still active.
        while service.wake.0.lock().unwrap().nudge {
            assert!(Instant::now() < deadline, "worker did not wake");
            thread::yield_now();
        }
        drop(action);
        loop {
            if matches!(
                service.execute(Command::Revision).unwrap(),
                Reply::Revision(1)
            ) {
                break;
            }
            assert!(Instant::now() < deadline, "online check was lost");
            thread::sleep(Duration::from_millis(5));
        }
        worker.shutdown(Duration::from_secs(1));
    }

    #[test]
    fn background_sync_preserves_playing_track_and_skips_noop_scan() {
        let g1 = PathBuf::from("/tmp/feoms-g1");
        let g2 = PathBuf::from("/tmp/feoms-g2");
        let t1 = track("tracks/acc/a", "Song A");
        let t2 = track("tracks/acc/b", "Song B");

        let scans = Arc::new(AtomicUsize::new(0));
        let fail_save = Arc::new(AtomicBool::new(false));
        let tracks_by_root = Arc::new(Mutex::new(HashMap::from([
            (g1.clone(), vec![t1.clone()]),
            (g2.clone(), vec![t1.clone(), t2.clone()]),
        ])));
        let identities = Arc::new(Mutex::new(HashMap::from([
            ((g1.clone(), t1.id.clone()), ("acc".into(), "sha-a".into())),
            ((g2.clone(), t1.id.clone()), ("acc".into(), "sha-a".into())),
            ((g2.clone(), t2.id.clone()), ("acc".into(), "sha-b".into())),
        ])));
        let next_sync = Arc::new(Mutex::new(None));
        let published_calls = Arc::new(Mutex::new(Vec::new()));

        let initial = Library {
            drive: Some(DriveFolder {
                id: "feoms-id".into(),
                name: "FEOMS".into(),
                downloaded: 1,
                reused: 0,
                removed: 0,
            }),
            folder: Some(g1.clone()),
            tracks: vec![t1.clone()],
            skipped: 0,
        };
        let service = Service::new(
            Box::new(FakeCollection {
                initial,
                scans: Arc::clone(&scans),
                fail_save: Arc::clone(&fail_save),
                tracks_by_root,
            }),
            Box::new(FakeAudio::default()),
            Some(Drive {
                auth: Arc::new(FakeAuth(AuthStatus {
                    configured: true,
                    connected: true,
                    needs_reconnect: false,
                })),
                remote: Box::new(FakeRemote::new(
                    Arc::clone(&next_sync),
                    Arc::clone(&identities),
                    Arc::clone(&published_calls),
                    Arc::new(Mutex::new(None)),
                )),
            }),
        )
        .unwrap();

        // Start playing track A from g1.
        service
            .execute(Command::Play { id: t1.id.clone() })
            .unwrap();

        // 1. No-op background tick: should skip scan and keep revision == 0.
        *next_sync.lock().unwrap() = Some(SyncResult {
            root: g1.clone(),
            folder_id: "feoms-id".into(),
            folder_name: "FEOMS".into(),
            downloaded: 0,
            reused: 1,
            removed: 0,
            changed: false,
            commit_cursor: Some("tok-1".into()),
        });
        service.run_background_tick();
        assert_eq!(scans.load(Ordering::SeqCst), 0);
        assert!(matches!(
            service.execute(Command::Revision).unwrap(),
            Reply::Revision(0)
        ));
        assert_eq!(
            published_calls.lock().unwrap().last().unwrap().2.as_deref(),
            Some("tok-1")
        );

        // 2. New generation g2 adds unrelated track B while track A is playing.
        // Playback must continue uninterrupted and g1 must be kept in keep_roots.
        *next_sync.lock().unwrap() = Some(SyncResult {
            root: g2.clone(),
            folder_id: "feoms-id".into(),
            folder_name: "FEOMS".into(),
            downloaded: 1,
            reused: 1,
            removed: 0,
            changed: true,
            commit_cursor: Some("tok-2".into()),
        });
        service.run_background_tick();
        assert_eq!(scans.load(Ordering::SeqCst), 1);
        match service.execute(Command::State).unwrap() {
            Reply::Playback(p) => {
                assert_eq!(p.phase, Phase::Playing);
                assert_eq!(p.track_id.as_deref(), Some(t1.id.as_str()));
            }
            _ => panic!("expected playback"),
        }
        let last_pub = published_calls.lock().unwrap().last().unwrap().clone();
        assert_eq!(last_pub.0, g2);
        assert!(last_pub.1.contains(&g1));
        assert_eq!(last_pub.2.as_deref(), Some("tok-2"));

        // 3. Save failure must NOT stop playback or mutate the library.
        fail_save.store(true, Ordering::SeqCst);
        *next_sync.lock().unwrap() = Some(SyncResult {
            root: g1.clone(),
            folder_id: "feoms-id".into(),
            folder_name: "FEOMS".into(),
            downloaded: 0,
            reused: 0,
            removed: 2,
            changed: true,
            commit_cursor: Some("tok-3".into()),
        });
        service.run_background_tick();
        match service.execute(Command::State).unwrap() {
            Reply::Playback(p) => assert_eq!(p.phase, Phase::Playing),
            _ => panic!("expected playback"),
        }
    }

    #[test]
    fn local_desktop_folder_survives_background_sync_and_drive_upload() {
        let local = PathBuf::from("/tmp/feoms-local-music");
        let drive_gen = PathBuf::from("/tmp/feoms-drive-g1");
        let scans = Arc::new(AtomicUsize::new(0));
        let next_sync = Arc::new(Mutex::new(Some(SyncResult {
            root: drive_gen.clone(),
            folder_id: "feoms-id".into(),
            folder_name: "FEOMS".into(),
            downloaded: 1,
            reused: 0,
            removed: 0,
            changed: true,
            commit_cursor: Some("tok-up".into()),
        })));
        let upload_report = Arc::new(Mutex::new(Some(UploadReport {
            folder_id: "feoms-id".into(),
            folder_name: "FEOMS".into(),
            uploaded: vec![UploadedTrack {
                path: PathBuf::from("/tmp/new.flac"),
                file_id: "file-1".into(),
                name: "new.flac".into(),
                size: 1234,
                md5: None,
            }],
            failed: vec![],
            synced: false,
            published_to_library: false,
            sync_error: None,
        })));
        let initial = Library {
            drive: None,
            folder: Some(local.clone()),
            tracks: vec![track("local.flac", "Local")],
            skipped: 0,
        };
        let service = Service::new(
            Box::new(FakeCollection {
                initial,
                scans: Arc::clone(&scans),
                fail_save: Arc::new(AtomicBool::new(false)),
                tracks_by_root: Arc::new(Mutex::new(HashMap::new())),
            }),
            Box::new(FakeAudio::default()),
            Some(Drive {
                auth: Arc::new(FakeAuth(AuthStatus {
                    configured: true,
                    connected: true,
                    needs_reconnect: false,
                })),
                remote: Box::new(FakeRemote::new(
                    Arc::clone(&next_sync),
                    Arc::new(Mutex::new(HashMap::new())),
                    Arc::new(Mutex::new(Vec::new())),
                    upload_report,
                )),
            }),
        )
        .unwrap();

        // A background tick downloads into the dedicated Drive cache while the local folder stays active.
        service.run_background_tick();
        assert_eq!(scans.load(Ordering::SeqCst), 0);
        assert!(next_sync.lock().unwrap().is_none());
        assert!(service.telemetry.lock().unwrap().last_synced_at.is_some());
        *next_sync.lock().unwrap() = Some(SyncResult {
            root: drive_gen,
            folder_id: "feoms-id".into(),
            folder_name: "FEOMS".into(),
            downloaded: 1,
            reused: 1,
            removed: 0,
            changed: true,
            commit_cursor: Some("tok-after-upload".into()),
        });

        // Explicit DriveUpload while local folder is active uploads & caches Drive without clobbering local.
        let reply = service
            .execute(Command::DriveUpload {
                paths: vec![PathBuf::from("/tmp/new.flac")],
            })
            .unwrap();
        match reply {
            Reply::Upload(report) => {
                assert_eq!(report.uploaded.len(), 1);
                assert!(report.synced);
                assert!(!report.published_to_library);
            }
            _ => panic!("expected upload report"),
        }
        match service.execute(Command::Library).unwrap() {
            Reply::Library(lib) => {
                assert!(lib.drive.is_none());
                assert_eq!(lib.folder.as_ref(), Some(&local));
            }
            _ => panic!("expected library"),
        }
    }

    #[test]
    fn failing_audio_stop_still_publishes_saved_library() {
        struct FailingStopAudio(Playback);
        impl Audio for FailingStopAudio {
            fn play(&mut self, id: &str, _: &Path) -> Result<(), String> {
                self.0 = Playback {
                    track_id: Some(id.to_owned()),
                    phase: Phase::Playing,
                    position_secs: 1.0,
                    error: None,
                };
                Ok(())
            }
            fn pause(&mut self) -> Result<(), String> {
                Ok(())
            }
            fn resume(&mut self) -> Result<(), String> {
                Ok(())
            }
            fn stop(&mut self) -> Result<(), String> {
                Err("audio backend stuck".into())
            }
            fn state(&mut self) -> Playback {
                self.0.clone()
            }
        }

        let g1 = PathBuf::from("/tmp/feoms-stop-g1");
        let g2 = PathBuf::from("/tmp/feoms-stop-g2");
        let t1 = track("tracks/acc/a", "Old Song");
        let tracks_by_root = Arc::new(Mutex::new(HashMap::from([
            (g1.clone(), vec![t1.clone()]),
            (g2.clone(), vec![]),
        ])));
        let initial = Library {
            drive: Some(DriveFolder {
                id: "feoms-id".into(),
                name: "FEOMS".into(),
                downloaded: 1,
                reused: 0,
                removed: 0,
            }),
            folder: Some(g1.clone()),
            tracks: vec![t1.clone()],
            skipped: 0,
        };
        let service = Service::new(
            Box::new(FakeCollection {
                initial,
                scans: Arc::new(AtomicUsize::new(0)),
                fail_save: Arc::new(AtomicBool::new(false)),
                tracks_by_root,
            }),
            Box::new(FailingStopAudio(Playback::default())),
            Some(Drive {
                auth: Arc::new(FakeAuth(AuthStatus {
                    configured: true,
                    connected: true,
                    needs_reconnect: false,
                })),
                remote: Box::new(FakeRemote::new(
                    Arc::new(Mutex::new(Some(SyncResult {
                        root: g2.clone(),
                        folder_id: "feoms-id".into(),
                        folder_name: "FEOMS".into(),
                        downloaded: 0,
                        reused: 0,
                        removed: 1,
                        changed: true,
                        commit_cursor: Some("tok-stop".into()),
                    }))),
                    Arc::new(Mutex::new(HashMap::new())),
                    Arc::new(Mutex::new(Vec::new())),
                    Arc::new(Mutex::new(None)),
                )),
            }),
        )
        .unwrap();

        service.execute(Command::Play { id: t1.id }).unwrap();
        service.run_background_tick();
        match service.execute(Command::Library).unwrap() {
            Reply::Library(lib) => {
                assert_eq!(lib.folder.as_ref(), Some(&g2));
                assert!(lib.tracks.is_empty());
            }
            _ => panic!("expected library"),
        }
        assert!(matches!(
            service.execute(Command::Revision).unwrap(),
            Reply::Revision(1)
        ));
    }

    #[test]
    fn manual_default_sync_after_account_switch_uses_new_account_folder() {
        let acct_a_root = PathBuf::from("/tmp/feoms-acct-a-g1");
        let acct_b_root = PathBuf::from("/tmp/feoms-acct-b-g1");
        let synced_folders = Arc::new(Mutex::new(Vec::new()));
        let mut remote = FakeRemote::new(
            Arc::new(Mutex::new(Some(SyncResult {
                root: acct_b_root.clone(),
                folder_id: "feoms-id".into(),
                folder_name: "FEOMS".into(),
                downloaded: 0,
                reused: 0,
                removed: 0,
                changed: true,
                commit_cursor: Some("tok-b".into()),
            }))),
            Arc::new(Mutex::new(HashMap::new())),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(None)),
        );
        remote.synced_folders = Arc::clone(&synced_folders);
        remote.account_matches_value = Arc::new(AtomicBool::new(false));

        let initial = Library {
            drive: Some(DriveFolder {
                id: "acct-a-shared-folder".into(),
                name: "Shared From A".into(),
                downloaded: 1,
                reused: 0,
                removed: 0,
            }),
            folder: Some(acct_a_root),
            tracks: vec![track("tracks/acct-a/a", "Track A")],
            skipped: 0,
        };
        let service = Service::new(
            Box::new(FakeCollection {
                initial,
                scans: Arc::new(AtomicUsize::new(0)),
                fail_save: Arc::new(AtomicBool::new(false)),
                tracks_by_root: Arc::new(Mutex::new(HashMap::from([(acct_b_root, vec![])]))),
            }),
            Box::new(FakeAudio::default()),
            Some(Drive {
                auth: Arc::new(FakeAuth(AuthStatus {
                    configured: true,
                    connected: true,
                    needs_reconnect: false,
                })),
                remote: Box::new(remote),
            }),
        )
        .unwrap();

        service
            .execute(Command::DriveSync { folder: None })
            .unwrap();
        assert_eq!(*synced_folders.lock().unwrap(), vec!["feoms-id".to_owned()]);
    }

    #[test]
    fn upload_commit_marker_failure_reports_unsynced_while_preserving_uploads() {
        let local = PathBuf::from("/tmp/feoms-local-commit-fail");
        let drive_gen = PathBuf::from("/tmp/feoms-drive-commit-fail-g1");
        let mut remote = FakeRemote::new(
            Arc::new(Mutex::new(Some(SyncResult {
                root: drive_gen,
                folder_id: "feoms-id".into(),
                folder_name: "FEOMS".into(),
                downloaded: 1,
                reused: 0,
                removed: 0,
                changed: true,
                commit_cursor: Some("tok-up".into()),
            }))),
            Arc::new(Mutex::new(HashMap::new())),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Some(UploadReport {
                folder_id: "feoms-id".into(),
                folder_name: "FEOMS".into(),
                uploaded: vec![UploadedTrack {
                    path: PathBuf::from("/tmp/new.flac"),
                    file_id: "file-1".into(),
                    name: "new.flac".into(),
                    size: 1234,
                    md5: None,
                }],
                failed: vec![],
                synced: false,
                published_to_library: false,
                sync_error: None,
            }))),
        );
        remote.fail_published = Arc::new(AtomicBool::new(true));

        let initial = Library {
            drive: None,
            folder: Some(local.clone()),
            tracks: vec![track("local.flac", "Local")],
            skipped: 0,
        };
        let service = Service::new(
            Box::new(FakeCollection {
                initial,
                scans: Arc::new(AtomicUsize::new(0)),
                fail_save: Arc::new(AtomicBool::new(false)),
                tracks_by_root: Arc::new(Mutex::new(HashMap::new())),
            }),
            Box::new(FakeAudio::default()),
            Some(Drive {
                auth: Arc::new(FakeAuth(AuthStatus {
                    configured: true,
                    connected: true,
                    needs_reconnect: false,
                })),
                remote: Box::new(remote),
            }),
        )
        .unwrap();

        match service
            .execute(Command::DriveUpload {
                paths: vec![PathBuf::from("/tmp/new.flac")],
            })
            .unwrap()
        {
            Reply::Upload(report) => {
                assert_eq!(report.uploaded.len(), 1);
                assert!(!report.synced);
                assert!(!report.published_to_library);
                assert!(report.sync_error.is_some());
            }
            _ => panic!("expected upload report"),
        }
    }
}
