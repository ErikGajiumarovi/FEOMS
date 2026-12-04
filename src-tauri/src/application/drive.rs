use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
};

pub(crate) fn valid_file_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthStatus {
    pub configured: bool,
    pub connected: bool,
    #[serde(default)]
    pub needs_reconnect: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DriveItem {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncMode {
    /// Explicit sync: full folder enumeration and local cache integrity verification.
    Full,
    /// Background sync: cheap Drive changes cursor check first, full diff only when changed.
    Background,
}

#[derive(Debug)]
pub struct SyncResult {
    pub root: PathBuf,
    pub folder_id: String,
    pub folder_name: String,
    pub downloaded: usize,
    pub reused: usize,
    pub removed: usize,
    pub changed: bool,
    /// Changes API cursor to persist only after index publication succeeds.
    pub commit_cursor: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadedTrack {
    pub path: PathBuf,
    pub file_id: String,
    pub name: String,
    pub size: u64,
    pub md5: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadFailure {
    pub path: PathBuf,
    pub error: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadReport {
    pub folder_id: String,
    pub folder_name: String,
    pub uploaded: Vec<UploadedTrack>,
    pub failed: Vec<UploadFailure>,
    pub synced: bool,
    pub published_to_library: bool,
    pub sync_error: Option<String>,
}

pub trait DriveAuth: Send + Sync {
    fn status(&self) -> Result<AuthStatus, String>;
    fn connect(&self) -> Result<AuthStatus, String>;
    fn disconnect(&self) -> Result<AuthStatus, String>;
    fn token(&self) -> Result<String, String>;
    fn invalidate(&self);
    fn personal_scope(&self) -> Result<bool, String> {
        Ok(false)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadPhase {
    Queued,
    Downloading,
    Verified,
}

#[derive(Clone, Debug, Serialize)]
pub struct DownloadTrack {
    pub id: String,
    pub name: String,
    pub phase: DownloadPhase,
    pub received_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Default, Debug, Serialize)]
pub struct DownloadPage {
    pub offset: usize,
    pub total: usize,
    pub verified: usize,
    pub tracks: Vec<DownloadTrack>,
}

pub trait DriveRemote: Send + Sync {
    fn downloads(&self, _offset: Option<usize>, _limit: usize) -> DownloadPage {
        DownloadPage::default()
    }
    fn folders(&self, parent: &str) -> Result<Vec<DriveItem>, String>;
    fn ensure_writable_folder(&self) -> Result<DriveItem, String>;
    fn writable_folder(&self) -> Option<DriveItem> {
        None
    }
    fn upload(&self, paths: &[PathBuf], cancel: &AtomicBool) -> Result<UploadReport, String>;
    fn sync(
        &self,
        folder: &str,
        published_root: Option<&Path>,
        mode: SyncMode,
        cancel: &AtomicBool,
    ) -> Result<SyncResult, String>;
    fn published(
        &self,
        _root: &Path,
        _keep_roots: &[PathBuf],
        _cursor: Option<&str>,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Clears cached active-account pointers when disconnecting so a later account
    /// cannot inherit the previous account's writable folder status.
    fn on_disconnect(&self) {}
    /// Checks whether a published Drive snapshot root belongs to the currently authenticated account.
    fn account_matches(&self, _root: &Path) -> Result<bool, String> {
        Ok(true)
    }
    /// Returns `(account_key, local_sha256)` for a track inside a published Drive snapshot.
    fn track_identity(&self, _root: &Path, _track_id: &str) -> Option<(String, String)> {
        None
    }
    fn authenticated_account_key(&self) -> Result<String, String> {
        Err("Не удалось подтвердить аккаунт Google Drive.".into())
    }
    fn personal_sync(&self) -> Result<Box<dyn super::user_sync::Remote + '_>, String> {
        Err("Хранилище личных данных Google Drive недоступно.".into())
    }
}

pub struct Drive {
    pub auth: Arc<dyn DriveAuth>,
    pub remote: Box<dyn DriveRemote>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DriveStatus {
    #[serde(flatten)]
    pub auth: AuthStatus,
    pub folder_id: Option<String>,
    pub folder_name: Option<String>,
    pub writable_folder_id: Option<String>,
    pub writable_folder_name: Option<String>,
    pub busy: bool,
    pub syncing: bool,
    pub last_synced_at: Option<u64>,
    pub last_sync_error: Option<String>,
    pub mobile: bool,
}
