mod catalog;
#[cfg(desktop)]
pub(crate) use catalog::{m3u_filename, write_m3u_track};
pub mod drive;
pub mod listening;
pub mod playback;
pub mod ports;
pub mod store;
pub mod user_sync;

use crate::domain::{
    AlbumSummary, ArtistSummary, AudioSettings, DriveFolder, GenreSummary, Library, LibraryPage,
    LibrarySortBy, ListeningStats, M3uExport, M3uImportReport, Phase, Playback,
    PlaybackContextKind, Playlist, PlaylistSummary, QueueInsertPosition, QueueState, RepeatMode,
    ReplayGainMode, SmartPlaylistKind, SortDirection, StorageInfo, Track, TrackArtwork,
    TrackLyrics,
};
use drive::{AuthStatus, Drive, DriveItem, DriveStatus, SyncMode, SyncResult, UploadReport};
use listening::{ListeningHistory, ListeningStore};
use playback::{load_library_resume, PlaybackEvent, Transport};
use ports::{Audio, Collection, MediaInspector, NoMediaInspector};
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
use store::{InMemoryUserDataStore, UserDataStore};

const METADATA_INDEX_VERSION: &str = "2";
const METADATA_INDEX_KEY: &str = "metadata_index_version";

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    IsMobile,
    DriveStatus,
    DriveDownloads {
        offset: Option<u32>,
        limit: Option<u32>,
    },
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
    PersonalSyncStatus,
    PersonalSyncPreview,
    PersonalSyncEnable {
        account: String,
        import: bool,
    },
    PersonalSyncDisable,
    PersonalSyncNow,
    PersonalSyncSnapshot,
    PersonalSyncRecover {
        account: String,
    },
    PersonalSyncDevices,
    Library,
    Revision,
    State,
    Play {
        id: String,
        #[serde(default)]
        expected_source_key: Option<String>,
    },
    Pause,
    Resume,
    TogglePlayback,
    SetVolume {
        volume: f64,
    },
    SetMuted {
        muted: bool,
    },
    Stop,
    Next,
    Previous,
    Seek {
        position_secs: f64,
    },
    PlayContext {
        kind: PlaybackContextKind,
        id: Option<String>,
        name: Option<String>,
        track_ids: Option<Vec<String>>,
        start_track_id: Option<String>,
    },
    ResumeLastPlayback,
    ResumePersonalDevice {
        installation: String,
    },
    GetAudioSettings,
    SetRepeatMode {
        mode: RepeatMode,
    },
    SetShuffle {
        enabled: bool,
    },
    SetReplayGain {
        mode: ReplayGainMode,
    },
    SetEqualizer {
        enabled: bool,
        preset: String,
        bands: Option<[f32; 10]>,
    },
    GetQueue,
    QueueAdd {
        track_ids: Vec<String>,
        position: QueueInsertPosition,
    },
    QueueRemove {
        item_id: Option<String>,
        index: Option<usize>,
    },
    QueueMove {
        #[serde(default)]
        from: Option<usize>,
        #[serde(default)]
        to: Option<usize>,
        #[serde(default)]
        item_id: Option<String>,
        #[serde(default)]
        delta: Option<i32>,
        #[serde(default)]
        expected_revision: Option<u64>,
    },
    QueueClear,
    QueuePlayItem {
        item_id: String,
        #[serde(default)]
        expected_revision: Option<u64>,
    },
    QueuePlayContextIndex {
        index: usize,
        #[serde(default)]
        expected_revision: Option<u64>,
    },
    GetFavorites,
    SetFavorite {
        track_id: String,
        favorite: bool,
    },
    ToggleFavorite {
        track_id: String,
        request_id: Option<String>,
    },
    ListPlaylists,
    GetPlaylist {
        id: String,
    },
    CreatePlaylist {
        name: String,
        description: Option<String>,
    },
    UpdatePlaylist {
        id: String,
        name: String,
        description: Option<String>,
    },
    DeletePlaylist {
        id: String,
    },
    AddToPlaylist {
        playlist_id: String,
        track_ids: Vec<String>,
    },
    RemoveFromPlaylist {
        playlist_id: String,
        item_id: String,
    },
    ReorderPlaylist {
        playlist_id: String,
        #[serde(default)]
        from: Option<usize>,
        #[serde(default)]
        to: Option<usize>,
        #[serde(default)]
        item_id: Option<String>,
        #[serde(default)]
        delta: Option<i32>,
    },
    PlayPlaylist {
        playlist_id: String,
        start_track_id: Option<String>,
        #[serde(default)]
        start_item_id: Option<String>,
    },
    ExportPlaylistM3u {
        playlist_id: String,
    },
    ImportPlaylistM3u {
        name: String,
        content: String,
        #[serde(default)]
        base_dir: Option<PathBuf>,
    },
    GetSmartPlaylist {
        kind: SmartPlaylistKind,
    },
    ListAlbums,
    GetAlbumTracks {
        id: String,
    },
    SetAlbumTrack {
        id: String,
        track_id: String,
        included: bool,
    },
    ListArtists,
    ListGenres,
    LibraryQuery {
        query: Option<String>,
        artist: Option<String>,
        album: Option<String>,
        genre: Option<String>,
        codec: Option<String>,
        lossless_only: Option<bool>,
        hi_res_only: Option<bool>,
        favorites_only: Option<bool>,
        sort_by: Option<LibrarySortBy>,
        sort_dir: Option<SortDirection>,
        offset: Option<u32>,
        limit: Option<u32>,
        around_track_id: Option<String>,
    },
    PlayLibraryQuery {
        query: Option<String>,
        artist: Option<String>,
        album: Option<String>,
        genre: Option<String>,
        codec: Option<String>,
        lossless_only: Option<bool>,
        hi_res_only: Option<bool>,
        favorites_only: Option<bool>,
        sort_by: Option<LibrarySortBy>,
        sort_dir: Option<SortDirection>,
        start_track_id: Option<String>,
        name: Option<String>,
    },
    GetTrackArtwork {
        id: String,
        include_data: Option<bool>,
    },
    GetTrackLyrics {
        id: String,
    },
    ListeningHistory {
        offset: Option<u32>,
        limit: Option<u32>,
        #[serde(default)]
        query: Option<String>,
    },
    ListeningStats {
        days: Option<u32>,
        limit: Option<u32>,
        include_track_metrics: Option<bool>,
    },
    DeleteHistoryEntry {
        session_id: String,
    },
    GetStorageInfo,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum Reply {
    Scheduled(bool),
    IsMobile(bool),
    DriveStatus(DriveStatus),
    PersonalSyncStatus(user_sync::Status),
    PersonalSyncPreview(user_sync::ImportPreview),
    PersonalSyncDevices(Vec<user_sync::DeviceResume>),
    DriveDownloads(drive::DownloadPage),
    AuthStatus(AuthStatus),
    Folder(DriveItem),
    Folders(Vec<DriveItem>),
    Upload(UploadReport),
    Library(Arc<Library>),
    Revision(u64),
    Playback(Playback),
    ListeningHistory(ListeningHistory),
    AudioSettings(AudioSettings),
    Queue(QueueState),
    Tracks(Vec<Track>),
    Favorite(bool),
    Playlists(Vec<PlaylistSummary>),
    Playlist(Playlist),
    M3uExport(M3uExport),
    M3uImportReport(M3uImportReport),
    Albums(Vec<AlbumSummary>),
    Artists(Vec<ArtistSummary>),
    Genres(Vec<GenreSummary>),
    LibraryPage(LibraryPage),
    TrackArtwork(TrackArtwork),
    TrackLyrics(Option<TrackLyrics>),
    Deleted(bool),
    ListeningStats(ListeningStats),
    StorageInfo(StorageInfo),
}

struct Session {
    library: Arc<Library>,
    audio: Box<dyn Audio>,
    audio_settings: AudioSettings,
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
    user_data: Arc<dyn UserDataStore>,
    media: Arc<dyn MediaInspector>,
    session: Mutex<Session>,
    scan_lock: Mutex<()>,
    enrichment_attempted: AtomicBool,
    drive: Option<Drive>,
    personal_sync: Option<Arc<dyn user_sync::Store>>,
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
        Self::with_stores(
            collection,
            audio,
            drive,
            history,
            Arc::new(InMemoryUserDataStore::default()),
        )
    }

    pub fn with_stores(
        collection: Box<dyn Collection>,
        mut audio: Box<dyn Audio>,
        drive: Option<Drive>,
        history: Arc<dyn ListeningStore>,
        user_data: Arc<dyn UserDataStore>,
    ) -> Result<Self, String> {
        let library = Arc::new(collection.load()?);
        if library.folder.is_none() && library.tracks.is_empty() {
            user_data.set_meta(METADATA_INDEX_KEY, METADATA_INDEX_VERSION)?;
        }
        let mut settings = user_data.load_audio_settings()?.sanitized();
        if audio.supports_app_volume() {
            audio.set_volume(settings.volume)?;
            audio.set_muted(settings.muted)?;
        } else {
            settings.volume = 1.0;
            settings.muted = false;
        }
        audio.set_audio_dsp(0.0, &settings.equalizer)?;
        let resume = load_library_resume(user_data.as_ref(), &library)?;
        let transport = Transport::new(&library, settings.shuffle, resume);
        Ok(Self {
            collection,
            history,
            user_data,
            media: Arc::new(NoMediaInspector),
            session: Mutex::new(Session {
                library,
                audio,
                audio_settings: settings,
                playing_root: None,
                transport,
                revision: 0,
            }),
            scan_lock: Mutex::new(()),
            enrichment_attempted: AtomicBool::new(false),
            drive,
            personal_sync: None,
            drive_action: Mutex::new(()),
            telemetry: Mutex::new(SyncTelemetry::default()),
            cancel: Arc::new(AtomicBool::new(false)),
            wake: (Mutex::new(SyncWake::default()), Condvar::new()),
        })
    }

    pub fn with_media_inspector(mut self, media: Arc<dyn MediaInspector>) -> Self {
        self.media = media;
        self
    }

    pub fn with_personal_sync(mut self, store: Arc<dyn user_sync::Store>) -> Self {
        self.personal_sync = Some(store);
        self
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
        self.enrich_cached_metadata();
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
        self.enrich_cached_metadata();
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
        self.background_personal_sync(drive);
        let source = match lock(&self.session) {
            Ok(session) => active_source_of(&session.library),
            Err(_) => return,
        };
        let target_folder = match source {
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
        if let Err(err) = self.sync_drive_locked(folder_id, SyncMode::Background, account_switched)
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
            Command::DriveDownloads { offset, limit } => {
                let limit = limit.unwrap_or(8);
                if !(1..=200).contains(&limit) {
                    return Err("Download page size must be between 1 and 200.".into());
                }
                Ok(Reply::DriveDownloads(
                    self.drive()?
                        .remote
                        .downloads(offset.map(|n| n as usize), limit as usize),
                ))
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
            Command::PersonalSyncStatus
            | Command::PersonalSyncPreview
            | Command::PersonalSyncEnable { .. }
            | Command::PersonalSyncDisable
            | Command::PersonalSyncNow
            | Command::PersonalSyncSnapshot
            | Command::PersonalSyncRecover { .. }
            | Command::PersonalSyncDevices => self.personal_sync_command(command),
            Command::DriveConnect | Command::DriveDisconnect => {
                let action = self.begin_drive_action()?;
                let guard = TelemetryGuard::enter(&self.telemetry, true, false);
                let auth = &self.drive()?.auth;
                let connecting = matches!(command, Command::DriveConnect);
                let state = if connecting {
                    let previous = if let Some(store) = self.personal_sync.as_deref() {
                        let previous = store.active_account()?;
                        if previous.is_some() {
                            self.change_personal_profile(|| store.disable())?;
                        }
                        previous.map(|account| (store, account))
                    } else {
                        None
                    };
                    let status = auth.connect()?;
                    if status.connected {
                        self.clear_sync_error();
                        if let Some((store, account)) = previous {
                            if self.drive()?.remote.authenticated_account_key()? == account {
                                self.change_personal_profile(|| store.enable(&account, false))?;
                            }
                        }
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
                let item = self.drive()?.remote.ensure_writable_folder()?;
                self.sync_drive_locked(item.id.clone(), SyncMode::Full, true)?;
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
                    };
                    if try_publish {
                        match self.sync_drive_locked(
                            report.folder_id.clone(),
                            SyncMode::Full,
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
                        // Keep the selected Drive collection while caching the upload folder.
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
                self.sync_drive_locked(target, SyncMode::Full, true)
                    .map(|(reply, _)| reply)
            }
            Command::Library => Ok(Reply::Library(Arc::clone(&lock(&self.session)?.library))),
            Command::Revision => Ok(Reply::Revision(lock(&self.session)?.revision)),
            Command::State
            | Command::Play { .. }
            | Command::PlayContext { .. }
            | Command::PlayPlaylist { .. }
            | Command::PlayLibraryQuery { .. }
            | Command::QueuePlayItem { .. }
            | Command::QueuePlayContextIndex { .. }
            | Command::Pause
            | Command::TogglePlayback
            | Command::Resume
            | Command::ResumeLastPlayback
            | Command::ResumePersonalDevice { .. }
            | Command::Stop
            | Command::Next
            | Command::Previous
            | Command::Seek { .. }
            | Command::GetAudioSettings
            | Command::SetVolume { .. }
            | Command::SetMuted { .. }
            | Command::SetRepeatMode { .. }
            | Command::SetShuffle { .. }
            | Command::SetReplayGain { .. }
            | Command::SetEqualizer { .. } => self.playback_command(command),
            other => self.catalog_command(other),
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

    fn sync_drive_locked(
        &self,
        folder: String,
        mode: SyncMode,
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
        };
        if !compatible {
            // Keep the selected Drive collection when refreshing another folder.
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

    #[cfg(test)]
    fn replace_test_collection(&self, root: impl AsRef<std::path::Path>) -> Result<Reply, String> {
        let library = self.collection.scan(root.as_ref())?;
        self.publish(library)
    }

    fn enrich_cached_metadata(&self) {
        if let Err(error) = self.enrich_cached_metadata_if_needed() {
            eprintln!("FEOMS: {error}");
        }
    }

    fn enrich_cached_metadata_if_needed(&self) -> Result<(), String> {
        if self.enrichment_attempted.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let _scan = lock(&self.scan_lock)?;
        if self.user_data.get_meta(METADATA_INDEX_KEY)?.as_deref() == Some(METADATA_INDEX_VERSION) {
            return Ok(());
        }
        let previous = Arc::clone(&lock(&self.session)?.library);
        if let Some(root) = &previous.folder {
            let mut library = self.collection.scan(root)?;
            let scanned_ids: std::collections::HashSet<_> = library
                .tracks
                .iter()
                .map(|track| track.id.as_str())
                .collect();
            let preserved: Vec<_> = previous
                .tracks
                .iter()
                .filter(|track| {
                    !scanned_ids.contains(track.id.as_str())
                        && self.collection.resolve(root, &track.id).is_ok()
                })
                .cloned()
                .collect();
            library.drive.clone_from(&previous.drive);
            let incomplete = !preserved.is_empty();
            if incomplete {
                library.tracks.extend(preserved);
                crate::search::sort_tracks_by_title(&mut library.tracks);
            }
            if library.tracks != previous.tracks
                || library.skipped != previous.skipped
                || library.drive != previous.drive
                || library.folder != previous.folder
            {
                self.publish_index(library)?;
            }
            if !incomplete {
                self.user_data
                    .set_meta(METADATA_INDEX_KEY, METADATA_INDEX_VERSION)?;
            }
        }
        Ok(())
    }

    fn publish(&self, library: Library) -> Result<Reply, String> {
        let reply = self.publish_index(library)?;
        self.user_data
            .set_meta(METADATA_INDEX_KEY, METADATA_INDEX_VERSION)?;
        Ok(reply)
    }

    fn publish_index(&self, library: Library) -> Result<Reply, String> {
        // Persist index before mutating session or stopping playback so a failed save
        // leaves the previous library and playback intact.
        self.collection.save(&library)?;

        let mut session = lock(&self.session)?;
        self.reconcile_playback(
            &mut session,
            PlaybackEvent::Publish(library),
            Instant::now(),
        )?;
        Ok(Reply::Library(Arc::clone(&session.library)))
    }

    fn can_keep_playing(&self, library: &Library, next: &Library, current: &str) -> bool {
        let before = library.tracks.iter().find(|t| t.id == current);
        let after = next.tracks.iter().find(|t| t.id == current);
        match (before, after) {
            (Some(old_track), Some(new_track)) if old_track.same_audio_stream(new_track) => {
                if library.folder == next.folder {
                    library.drive.as_ref().map(|drive| &drive.id)
                        == next.drive.as_ref().map(|drive| &drive.id)
                } else if let (
                    Some(old_drive),
                    Some(new_drive),
                    Some(old_root),
                    Some(new_root),
                    Some(drive),
                ) = (
                    &library.drive,
                    &next.drive,
                    &library.folder,
                    &next.folder,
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
        }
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
                ..Playback::default()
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
        authenticated_key: Result<String, String>,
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
                authenticated_key: Err("account identity unavailable".into()),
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
        fn authenticated_account_key(&self) -> Result<String, String> {
            self.authenticated_key.clone()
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
            ..Track::default()
        }
    }

    #[test]
    fn authorizing_media_without_appdata_only_restores_a_confirmed_owner() {
        use crate::application::user_sync::Store;

        let account = user_sync::digest(b"A");
        for key in [
            Ok(account.clone()),
            Ok(user_sync::digest(b"B")),
            Err("offline".into()),
        ] {
            let matched = key.as_ref().is_ok_and(|key| key == &account);
            let expected_error = key.is_err();
            let dir = tempfile::tempdir().unwrap();
            let db = Arc::new(crate::DeviceDatabase::open(dir.path()).unwrap());
            db.enable(&account, false).unwrap();
            let mut remote = FakeRemote::new(
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
            );
            remote.authenticated_key = key;
            let service = Service::with_stores(
                Box::new(FakeCollection {
                    initial: Library::default(),
                    scans: Default::default(),
                    fail_save: Default::default(),
                    tracks_by_root: Default::default(),
                }),
                Box::new(FakeAudio::default()),
                Some(Drive {
                    remote: Box::new(remote),
                    auth: Arc::new(FakeAuth(AuthStatus {
                        configured: true,
                        connected: true,
                        needs_reconnect: false,
                    })),
                }),
                db.clone(),
                db.clone(),
            )
            .unwrap()
            .with_personal_sync(db.clone());
            assert_eq!(
                service.execute(Command::DriveConnect).is_err(),
                expected_error
            );
            assert_eq!(
                db.active_account().unwrap(),
                matched.then(|| account.clone())
            );
        }
    }

    #[test]
    fn startup_restores_the_local_library_resume_with_a_shared_profile_selected() {
        use crate::application::user_sync::Store;
        use crate::domain::ResumeState;

        let dir = tempfile::tempdir().unwrap();
        let account = user_sync::digest(b"A");
        let library = Library {
            folder: Some(dir.path().to_owned()),
            tracks: vec![track("a.flac", "A")],
            ..Library::default()
        };
        let source_key =
            playback::track_source_key(&playback::source_prefix(&library, dir.path()), "a.flac");
        let db = crate::DeviceDatabase::open(dir.path()).unwrap();
        db.enable(&account, false).unwrap();
        db.save_resume_state(Some(&ResumeState {
            source_key,
            track_id: "a.flac".into(),
            position_secs: 25.0,
            updated_at: 1,
        }))
        .unwrap();
        drop(db);
        let db = Arc::new(crate::DeviceDatabase::open(dir.path()).unwrap());
        let service = Service::with_stores(
            Box::new(FakeCollection {
                initial: library,
                scans: Default::default(),
                fail_save: Default::default(),
                tracks_by_root: Default::default(),
            }),
            Box::new(FakeAudio::default()),
            None,
            db.clone(),
            db.clone(),
        )
        .unwrap();
        let Reply::Playback(playback) = service.execute(Command::State).unwrap() else {
            panic!("expected playback");
        };
        assert_eq!(playback.last_track_id.as_deref(), Some("a.flac"));
        assert_eq!(playback.last_position_secs, Some(25.0));
    }

    #[test]
    fn incomplete_metadata_enrichment_preserves_offline_tracks_and_retries() {
        struct PartialScan {
            saved: Arc<Mutex<Library>>,
            scans: Arc<AtomicUsize>,
        }

        impl Collection for PartialScan {
            fn load(&self) -> Result<Library, String> {
                Ok(self.saved.lock().unwrap().clone())
            }

            fn scan(&self, folder: &Path) -> Result<Library, String> {
                let mut tracks = vec![track("zhuk.flac", "Жук")];
                let partial = self.scans.fetch_add(1, Ordering::Relaxed) == 0;
                if !partial {
                    tracks.insert(0, track("elka.flac", "Ёлка"));
                    tracks[0].genre = Some("Ambient".into());
                }
                Ok(Library {
                    folder: Some(folder.into()),
                    tracks,
                    skipped: usize::from(partial),
                    ..Library::default()
                })
            }

            fn save(&self, library: &Library) -> Result<(), String> {
                *self.saved.lock().unwrap() = library.clone();
                Ok(())
            }

            fn resolve(&self, folder: &Path, id: &str) -> Result<PathBuf, String> {
                let path = folder.join(id);
                if path.is_file() {
                    Ok(path)
                } else {
                    Err("missing offline file".into())
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        for file in ["elka.flac", "zhuk.flac"] {
            std::fs::write(dir.path().join(file), []).unwrap();
        }
        let drive = DriveFolder {
            id: "drive-folder".into(),
            name: "FEOMS".into(),
            downloaded: 2,
            reused: 0,
            removed: 0,
        };
        let elka = track("elka.flac", "Ёлка");
        let saved = Arc::new(Mutex::new(Library {
            folder: Some(dir.path().into()),
            drive: Some(drive.clone()),
            tracks: vec![
                track("zhuk.flac", "Жук"),
                elka.clone(),
                track("removed.flac", "Gone"),
            ],
            skipped: 0,
        }));
        let scans = Arc::new(AtomicUsize::new(0));
        let user_data = Arc::new(InMemoryUserDataStore::default());
        user_data.set_meta(METADATA_INDEX_KEY, "1").unwrap();
        let start_service = || {
            Service::with_stores(
                Box::new(PartialScan {
                    saved: saved.clone(),
                    scans: scans.clone(),
                }),
                Box::new(FakeAudio::default()),
                None,
                Arc::new(playback::NoListeningStore),
                user_data.clone(),
            )
            .unwrap()
        };
        let service = start_service();
        service.enrich_cached_metadata_if_needed().unwrap();
        let Reply::Library(library) = service.execute(Command::Library).unwrap() else {
            panic!("expected library");
        };
        assert_eq!(library.tracks, [elka, track("zhuk.flac", "Жук")]);
        assert_eq!(library.drive.as_ref().unwrap().id, drive.id);
        assert_eq!(saved.lock().unwrap().tracks, library.tracks);
        assert_eq!(
            service
                .user_data
                .get_meta(METADATA_INDEX_KEY)
                .unwrap()
                .as_deref(),
            Some("1")
        );

        drop(service);
        let service = start_service();
        service.enrich_cached_metadata_if_needed().unwrap();
        let Reply::Library(library) = service.execute(Command::Library).unwrap() else {
            panic!("expected library");
        };
        assert_eq!(library.tracks[0].genre.as_deref(), Some("Ambient"));
        assert_eq!(library.tracks.len(), 2);
        assert_eq!(
            service
                .user_data
                .get_meta(METADATA_INDEX_KEY)
                .unwrap()
                .as_deref(),
            Some(METADATA_INDEX_VERSION)
        );
    }

    #[test]
    fn unchanged_partial_metadata_enrichment_scans_once_without_republishing() {
        let root = PathBuf::from("offline-cache");
        let probed = track("a.flac", "A");
        let unprobed = track("b.flac", "B");
        let scans = Arc::new(AtomicUsize::new(0));
        let service = Service::new(
            Box::new(FakeCollection {
                initial: Library {
                    folder: Some(root.clone()),
                    tracks: vec![probed.clone(), unprobed.clone()],
                    ..Library::default()
                },
                scans: scans.clone(),
                fail_save: Arc::new(AtomicBool::new(true)),
                tracks_by_root: Arc::new(Mutex::new(HashMap::from([(root, vec![probed.clone()])]))),
            }),
            Box::new(FakeAudio::default()),
            None,
        )
        .unwrap();
        service.user_data.set_meta(METADATA_INDEX_KEY, "1").unwrap();

        service.enrich_cached_metadata_if_needed().unwrap();
        assert_eq!(scans.load(Ordering::Relaxed), 1);
        service.run_background_tick();
        service.run_background_tick();
        assert_eq!(scans.load(Ordering::Relaxed), 1);
        assert!(matches!(
            service.execute(Command::Revision),
            Ok(Reply::Revision(0))
        ));
        let Reply::Library(library) = service.execute(Command::Library).unwrap() else {
            panic!("expected library");
        };
        assert_eq!(library.tracks, [probed, unprobed]);
        assert_eq!(
            service
                .user_data
                .get_meta(METADATA_INDEX_KEY)
                .unwrap()
                .as_deref(),
            Some("1")
        );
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
            .user_data
            .set_meta(METADATA_INDEX_KEY, METADATA_INDEX_VERSION)
            .unwrap();
        service
            .execute(Command::Play {
                id: t1.id.clone(),
                expected_source_key: None,
            })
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
    fn selected_drive_folder_survives_background_sync_and_upload_to_feoms() {
        let selected = PathBuf::from("/tmp/feoms-selected-drive-music");
        let drive_gen = PathBuf::from("/tmp/feoms-drive-g1");
        let scans = Arc::new(AtomicUsize::new(0));
        let next_sync = Arc::new(Mutex::new(Some(SyncResult {
            root: selected.clone(),
            folder_id: "selected-id".into(),
            folder_name: "Selected Drive folder".into(),
            downloaded: 0,
            reused: 1,
            removed: 0,
            changed: false,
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
            drive: Some(DriveFolder {
                id: "selected-id".into(),
                name: "Selected Drive folder".into(),
                downloaded: 0,
                reused: 1,
                removed: 0,
            }),
            folder: Some(selected.clone()),
            tracks: vec![track("same.flac", "Selected")],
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

        // An unchanged selected Drive collection does not need reindexing.
        service
            .user_data
            .set_meta(METADATA_INDEX_KEY, METADATA_INDEX_VERSION)
            .unwrap();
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

        // Uploading to FEOMS caches the upload without switching the selected collection.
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
                assert_eq!(lib.drive.as_ref().unwrap().id, "selected-id");
                assert_eq!(lib.folder.as_ref(), Some(&selected));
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
                    ..Playback::default()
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

        service
            .user_data
            .set_meta(METADATA_INDEX_KEY, METADATA_INDEX_VERSION)
            .unwrap();
        service
            .execute(Command::Play {
                id: t1.id,
                expected_source_key: None,
            })
            .unwrap();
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
