use super::store::StoredPlaylistItem;
use crate::domain::{RepeatMode, ResumeState, Track};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

pub const VERSION: u32 = 2;
pub const MAX_OBJECT_BYTES: usize = 2 * 1024 * 1024;
pub const PART_BYTES: usize = 1024 * 1024;
pub const MAX_DOCUMENT_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_BATCH_EVENTS: usize = 256;
pub const MAX_FILES_PER_TICK: usize = 32;

pub fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn is_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

pub fn portable_key(account: &str, source: &str) -> bool {
    source
        .strip_prefix("drive:tracks/")
        .and_then(|path| path.split_once('/'))
        .is_some_and(|(owner, track)| owner == account && is_hash(track))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Change {
    Listen {
        id: String,
        source: String,
        track: Box<Track>,
        started_at: u64,
        milliseconds: u64,
    },
    DeleteListens {
        ids: Vec<String>,
    },
    Favorite {
        source: String,
        value: bool,
        at: u64,
    },
    Playlist {
        id: String,
        name: Option<String>,
        description: Option<String>,
        description_changed: bool,
        created: u64,
        updated: u64,
    },
    DeletePlaylist {
        id: String,
    },
    PlaylistOrder {
        id: String,
        updated: u64,
        edit: OrderEdit,
    },
    #[serde(rename = "bookmark")]
    LegacyBookmark {
        bookmark: LegacyBookmark,
    },
    #[serde(rename = "delete_bookmark")]
    LegacyDeleteBookmark {
        id: String,
    },
    Retired {
        sha256: String,
    },
    Resume {
        installation: String,
        state: Option<ResumeState>,
    },
    Controls {
        // Retain the v1/v2 wire field for old journal hashes. New operations leave it empty.
        #[serde(rename = "speed")]
        legacy_speed: Option<f64>,
        repeat: Option<RepeatMode>,
        shuffle: Option<bool>,
    },
}

// The original field order is required to reproduce v1 operation digests.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LegacyBookmark {
    pub id: String,
    pub source_key: String,
    pub track_id: String,
    pub position_secs: f64,
    pub label: String,
    pub created_at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OrderEdit {
    Add {
        items: Vec<StoredPlaylistItem>,
    },
    Move {
        item: String,
        before: Option<String>,
    },
    Remove {
        item: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Operation {
    pub writer: Uuid,
    pub seq: u64,
    pub clock: u64,
    pub imported: bool,
    pub change: Change,
}

impl Operation {
    pub fn retire_bookmark(&mut self) -> Result<bool, serde_json::Error> {
        if !matches!(
            self.change,
            Change::LegacyBookmark { .. } | Change::LegacyDeleteBookmark { .. }
        ) {
            return Ok(false);
        }
        self.change = Change::Retired {
            sha256: digest(&serde_json::to_vec(self)?),
        };
        Ok(true)
    }

    pub fn rank(&self) -> String {
        format!(
            "{}:{:020}:{}:{:020}",
            u8::from(!self.imported),
            self.clock,
            self.writer,
            self.seq
        )
    }
}

#[derive(Serialize, Deserialize)]
pub struct Document {
    pub version: u32,
    pub account: String,
    pub contents: Contents,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Contents {
    Operations {
        operations: Vec<Operation>,
    },
    Snapshot {
        sqlite: String,
    },
    Recovery {
        sqlite: String,
        replaces: Vec<String>,
    },
    Manifest {
        sha256: String,
        size: usize,
        parts: Vec<Part>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Part {
    pub id: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Status {
    pub enabled: bool,
    pub authorized: bool,
    pub account: Option<String>,
    pub pending_operations: u64,
    pub pending_downloads: u64,
    pub last_sync: Option<u64>,
    pub repair_required: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ImportPreview {
    pub account: String,
    pub label: Option<String>,
    pub listening_sessions: usize,
    pub favorites: usize,
    pub playlists: usize,
    pub skipped: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceResume {
    pub installation: String,
    pub state: ResumeState,
}

pub struct Listing {
    pub items: Vec<RemoteItem>,
    pub next: Option<String>,
}

pub struct RemoteItem {
    pub id: String,
    pub removed: bool,
    pub part: bool,
}

pub struct ChangesPage {
    pub items: Vec<RemoteItem>,
    pub next: String,
    pub complete: bool,
}

/// A session with credentials pinned to a single verified Google account.
pub trait Remote {
    fn account(&self) -> &str;
    fn label(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn new_id(&self) -> Result<String, String>;
    fn start_cursor(&self) -> Result<String, String>;
    fn list(&self, token: Option<&str>) -> Result<Listing, String>;
    /// None means an invalid cursor and requires a fresh inventory.
    fn changes(&self, token: &str) -> Result<Option<ChangesPage>, String>;
    fn read(&self, id: &str) -> Result<Option<Vec<u8>>, String>;
    fn create(&self, id: &str, bytes: &[u8], part: bool) -> Result<(), String>;
}

pub trait Store: Send + Sync {
    fn active_account(&self) -> Result<Option<String>, String>;
    fn preview(&self, account: &str) -> Result<ImportPreview, String>;
    fn enable(&self, account: &str, import: bool) -> Result<(), String>;
    fn disable(&self) -> Result<(), String>;
    fn status(&self) -> Result<Status, String>;
    fn sync(&self, remote: &dyn Remote, cancel: &AtomicBool, force: bool) -> Result<(), String>;
    fn snapshot(&self, remote: &dyn Remote, cancel: &AtomicBool) -> Result<(), String>;
    fn recover(&self, remote: &dyn Remote, cancel: &AtomicBool) -> Result<(), String>;
    fn devices(&self) -> Result<Vec<DeviceResume>, String>;
}

pub fn cancelled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        Err("Синхронизация остановлена.".into())
    } else {
        Ok(())
    }
}

impl super::Service {
    pub(super) fn personal_store(&self) -> Result<&dyn Store, String> {
        self.personal_sync
            .as_deref()
            .ok_or_else(|| "Личная синхронизация недоступна.".into())
    }

    pub(super) fn background_personal_sync(&self, drive: &super::Drive) {
        if let Some(store) = self.personal_sync.as_deref() {
            if store.active_account().ok().flatten().is_some() {
                if let Ok(remote) = drive.remote.personal_sync() {
                    let _ = store.sync(remote.as_ref(), &self.cancel, false);
                    self.refresh_personal_playback_state();
                }
            }
        }
    }

    fn personal_status(&self) -> Result<Status, String> {
        let mut status = self.personal_store()?.status()?;
        status.authorized = self
            .drive
            .as_ref()
            .is_some_and(|drive| drive.auth.personal_scope().unwrap_or(false));
        Ok(status)
    }

    pub(super) fn personal_sync_command(
        &self,
        command: super::Command,
    ) -> Result<super::Reply, String> {
        use super::{Command, Reply};
        let store = self.personal_store()?;
        match command {
            Command::PersonalSyncStatus => self.personal_status().map(Reply::PersonalSyncStatus),
            Command::PersonalSyncDevices => store.devices().map(Reply::PersonalSyncDevices),
            Command::PersonalSyncDisable => {
                let _drive = self.begin_drive_action()?;
                self.change_personal_profile(|| store.disable())?;
                self.personal_status().map(Reply::PersonalSyncStatus)
            }
            Command::PersonalSyncPreview => {
                let _drive = self.begin_drive_action()?;
                let remote = self.drive()?.remote.personal_sync()?;
                // Verify access to the app-specific change feed separately from media Drive.
                remote.start_cursor()?;
                let mut preview = store.preview(remote.account())?;
                preview.label = remote.label()?;
                Ok(Reply::PersonalSyncPreview(preview))
            }
            Command::PersonalSyncEnable { account, import } => {
                let _drive = self.begin_drive_action()?;
                let remote = self.drive()?.remote.personal_sync()?;
                if remote.account() != account {
                    return Err(
                        "Аккаунт изменился после предварительного просмотра импорта.".into(),
                    );
                }
                remote.start_cursor()?;
                self.change_personal_profile(|| store.enable(&account, import))?;
                self.nudge_background_sync();
                self.personal_status().map(Reply::PersonalSyncStatus)
            }
            Command::PersonalSyncNow
            | Command::PersonalSyncSnapshot
            | Command::PersonalSyncRecover { .. } => {
                let _drive = self.begin_drive_action()?;
                let remote = self.drive()?.remote.personal_sync()?;
                match command {
                    Command::PersonalSyncNow => store.sync(remote.as_ref(), &self.cancel, true)?,
                    Command::PersonalSyncSnapshot => {
                        store.snapshot(remote.as_ref(), &self.cancel)?
                    }
                    Command::PersonalSyncRecover { account } if account == remote.account() => {
                        store.recover(remote.as_ref(), &self.cancel)?;
                    }
                    Command::PersonalSyncRecover { .. } => {
                        return Err("Подключён другой аккаунт Google Drive.".into())
                    }
                    _ => unreachable!("personal sync operation"),
                }
                self.refresh_personal_playback_state();
                self.personal_status().map(Reply::PersonalSyncStatus)
            }
            _ => unreachable!("personal sync command"),
        }
    }
}
