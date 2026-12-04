mod exchange;
mod reduce;

use super::{
    database_error, listening::listen_entry, query_rows, user_data::load_playlist, DeviceDatabase,
};
use crate::{
    application::{
        store::UserDataStore,
        user_sync::{self, Change, DeviceResume, ImportPreview, Operation, Remote, Status, Store},
    },
    domain::ResumeState,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction};
use std::{
    fs,
    path::Path,
    sync::{atomic::AtomicBool, MutexGuard},
};
use uuid::Uuid;

const SELECTED: &str = "selected_personal_account";
const IMPORTED: &str = "initial_local_import";
const RESUME_DRAFT_CLOCK: &str = "resume_draft_clock";
const SQL: &str = "
    CREATE TABLE IF NOT EXISTS sync_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS sync_ops (
        writer TEXT NOT NULL, seq INTEGER NOT NULL CHECK(seq > 0),
        clock INTEGER NOT NULL, bytes BLOB NOT NULL,
        applied INTEGER NOT NULL, verified INTEGER NOT NULL, PRIMARY KEY(writer, seq)
    );
    CREATE INDEX IF NOT EXISTS sync_pending ON sync_ops(verified, applied, writer, seq);
    CREATE TABLE IF NOT EXISTS sync_frontier (writer TEXT PRIMARY KEY, seq INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS sync_rank (kind TEXT NOT NULL, id TEXT NOT NULL, rank TEXT NOT NULL,
        PRIMARY KEY(kind,id));
    CREATE TABLE IF NOT EXISTS sync_fields (kind TEXT NOT NULL, id TEXT NOT NULL, value TEXT,
        PRIMARY KEY(kind,id));
    CREATE TABLE IF NOT EXISTS sync_deleted (kind TEXT NOT NULL, id TEXT NOT NULL,
        PRIMARY KEY(kind,id));
    CREATE TABLE IF NOT EXISTS sync_order (
        playlist TEXT NOT NULL, rank TEXT NOT NULL, bytes BLOB NOT NULL, PRIMARY KEY(playlist,rank)
    );
    CREATE TABLE IF NOT EXISTS sync_playlist_dates (
        id TEXT PRIMARY KEY, created INTEGER, updated INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS sync_resume (device TEXT PRIMARY KEY, state TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS sync_requests (id TEXT PRIMARY KEY, source TEXT NOT NULL, result INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS sync_drafts (id TEXT PRIMARY KEY, bytes BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS sync_inbox (id TEXT PRIMARY KEY, removed INTEGER NOT NULL, part INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS sync_seen (id TEXT PRIMARY KEY, digest TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS sync_deferred (id TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS sync_upgrade_required (id TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS sync_damage (id TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS sync_replaced (id TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS sync_upload (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1), id TEXT NOT NULL,
        writer TEXT, first INTEGER, last INTEGER, bytes BLOB NOT NULL, document BLOB NOT NULL
    );
    CREATE TABLE IF NOT EXISTS sync_upload_parts (
        position INTEGER PRIMARY KEY, id TEXT NOT NULL, start INTEGER NOT NULL,
        length INTEGER NOT NULL, verified INTEGER NOT NULL DEFAULT 0
    );
";

pub(super) struct Identity {
    pub account: String,
    pub writer: Uuid,
    pub installation: String,
}

pub(super) fn initialize(connection: &mut Connection) -> Result<(), String> {
    let tx = connection.transaction().map_err(database_error)?;
    tx.execute_batch(SQL).map_err(database_error)?;
    tx.commit().map_err(database_error)
}

fn has_replica_schema(tx: &Transaction<'_>) -> Result<bool, String> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='sync_ops' AND type='table')",
        [],
        |row| row.get::<_, bool>(0),
    )
    .map_err(database_error)
}

pub(super) fn remove_playback_speed(tx: &Transaction<'_>) -> Result<(), String> {
    if has_replica_schema(tx)? {
        tx.execute_batch(
            "DELETE FROM sync_fields WHERE kind='controls' AND id='speed';
             DELETE FROM sync_rank WHERE kind='controls' AND id='speed';",
        )
        .map_err(database_error)?;
    }
    Ok(())
}

pub(super) fn retire_bookmarks(tx: &Transaction<'_>) -> Result<(), String> {
    if !has_replica_schema(tx)? {
        return Ok(());
    }
    let legacy = query_rows(
        tx,
        "SELECT bytes FROM sync_ops WHERE json_extract(CAST(bytes AS TEXT), '$.change.type')
            IN ('bookmark','delete_bookmark')",
        [],
        |row| row.get::<_, Vec<u8>>(0),
    )?;
    if !legacy.is_empty() {
        // Prepared v1 packages can contain the original payload, including after a lost ACK.
        // A new upload can overlap the old package because both decode to the same digest.
        tx.execute_batch("DELETE FROM sync_upload_parts; DELETE FROM sync_upload;")
            .map_err(database_error)?;
        for bytes in legacy {
            let mut op: Operation = decode(&bytes)?;
            op.retire_bookmark().map_err(database_error)?;
            tx.execute(
                "UPDATE sync_ops SET bytes=?3 WHERE writer=?1 AND seq=?2",
                params![op.writer.to_string(), op.seq, encode(&op)?],
            )
            .map_err(database_error)?;
        }
    }
    tx.execute_batch(
        "DELETE FROM sync_rank WHERE kind='bookmark';
         DELETE FROM sync_deleted WHERE kind='bookmark';",
    )
    .map_err(database_error)?;
    Ok(())
}

fn private_dir(path: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(database_error)?;
    if fs::symlink_metadata(path)
        .map_err(database_error)?
        .file_type()
        .is_symlink()
    {
        return Err("Каталог личной синхронизации не должен быть ссылкой.".into());
    }
    Ok(())
}

pub(super) fn meta(db: &Connection, key: &str) -> Result<Option<String>, String> {
    db.query_row("SELECT value FROM sync_meta WHERE key=?1", [key], |row| {
        row.get(0)
    })
    .optional()
    .map_err(database_error)
}

pub(super) fn set_meta(db: &Connection, key: &str, value: Option<&str>) -> Result<(), String> {
    let result = match value {
        Some(value) => db.execute(
            "INSERT INTO sync_meta VALUES (?1,?2)
            ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        ),
        None => db.execute("DELETE FROM sync_meta WHERE key=?1", [key]),
    };
    result.map(|_| ()).map_err(database_error)
}

impl DeviceDatabase {
    fn selected_lock(&self) -> Result<MutexGuard<'_, Option<Self>>, String> {
        self.0.selected.lock().map_err(database_error)
    }

    pub(super) fn personal_profile(&self) -> Result<Self, String> {
        Ok(self
            .selected_lock()?
            .clone()
            .unwrap_or_else(|| self.clone()))
    }

    pub(super) fn profile_for_track(&self, source: &str) -> Result<Self, String> {
        let profile = self.personal_profile()?;
        match &profile.0.replica {
            Some(identity) if !user_sync::portable_key(&identity.account, source) => {
                Ok(self.clone())
            }
            _ => Ok(profile),
        }
    }

    pub(super) fn identity(&self) -> Option<&Identity> {
        self.0.replica.as_ref()
    }

    pub(super) fn restore_replica_selection(&self) -> Result<(), String> {
        if let Some(account) = self.get_meta(SELECTED)? {
            let replica = self.open_replica(&account)?;
            *self.selected_lock()? = Some(replica);
        }
        Ok(())
    }

    fn installation(&self) -> Result<String, String> {
        let root = self.0.profile.join("personal-sync");
        private_dir(&root)?;
        let directory = fs::canonicalize(&root).map_err(database_error)?;
        let metadata = fs::metadata(&directory).map_err(database_error)?;
        let mut binding = directory.to_string_lossy().into_owned();
        if let Ok(created) = metadata.created() {
            binding.push_str(&format!(":{created:?}"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            binding.push_str(&format!(":{}:{}", metadata.dev(), metadata.ino()));
        }
        let binding = user_sync::digest(binding.as_bytes());
        let path = root.join("installation-id");
        match fs::read_to_string(&path) {
            Ok(record) => {
                if let Some((previous, id)) = record.split_once('\n') {
                    if previous == binding && Uuid::parse_str(id).is_ok() {
                        return Ok(id.into());
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(database_error(err)),
        }
        use std::io::Write;
        let id = Uuid::new_v4().to_string();
        let mut pending = tempfile::NamedTempFile::new_in(&root).map_err(database_error)?;
        write!(pending, "{binding}\n{id}").map_err(database_error)?;
        pending.as_file().sync_all().map_err(database_error)?;
        pending.persist(path).map_err(database_error)?;
        Ok(id)
    }

    fn open_replica(&self, account: &str) -> Result<Self, String> {
        if !user_sync::is_hash(account) {
            return Err("Некорректный профиль Google Drive.".into());
        }
        let installation = self.installation()?;
        let root = self.0.profile.join("personal-sync").join(account);
        private_dir(&root)?;
        Self::open_database(
            &root,
            Some(Identity {
                account: account.into(),
                writer: Uuid::new_v4(),
                installation,
            }),
        )
    }

    pub(super) fn record(
        &self,
        tx: &Transaction<'_>,
        change: Change,
        imported: bool,
    ) -> Result<(), String> {
        let identity = self
            .identity()
            .ok_or("Личный профиль синхронизации не выбран.")?;
        reduce::validate(&identity.account, &change)?;
        let writer = identity.writer.to_string();
        let previous: Option<u64> = tx
            .query_row(
                "SELECT seq FROM sync_frontier WHERE writer=?1",
                [&writer],
                |row| row.get(0),
            )
            .optional()
            .map_err(database_error)?;
        let seq = previous
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("Закончились номера операций.")?;
        let clock = next_clock(tx)?;
        let op = Operation {
            writer: identity.writer,
            seq,
            clock,
            imported,
            change,
        };
        let bytes = encode(&op)?;
        if bytes.len() > user_sync::MAX_DOCUMENT_BYTES - 512 {
            return Err("Операция превышает допустимый размер пакета личных данных.".into());
        }
        tx.execute(
            "INSERT INTO sync_ops VALUES (?1,?2,?3,?4,1,0)",
            params![writer, seq, clock, bytes],
        )
        .map_err(database_error)?;
        reduce::apply(tx, &op, &identity.installation)?;
        set_frontier(tx, &writer, seq)
    }

    pub(super) fn save_draft(
        &self,
        tx: &Transaction<'_>,
        id: &str,
        change: &Change,
    ) -> Result<(), String> {
        if matches!(change, Change::Resume { .. }) {
            let clock = next_clock(tx)?;
            set_meta(tx, RESUME_DRAFT_CLOCK, Some(&clock.to_string()))?;
        }
        tx.execute(
            "INSERT INTO sync_drafts VALUES (?1,?2) ON CONFLICT(id)
            DO UPDATE SET bytes=excluded.bytes",
            params![id, encode(change)?],
        )
        .map_err(database_error)?;
        Ok(())
    }

    fn verified_legacy_backup(&self) -> Result<Connection, String> {
        let root = self.0.profile.join("personal-sync");
        private_dir(&root)?;
        let file = tempfile::Builder::new()
            .prefix("local-before-import-")
            .suffix(".sqlite3")
            .tempfile_in(root)
            .map_err(database_error)?;
        let source = self.lock()?;
        source
            .backup("main", file.path(), None)
            .map_err(database_error)?;
        let copy = Connection::open_with_flags(file.path(), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(database_error)?;
        let result: String = copy
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .map_err(database_error)?;
        if result != "ok" {
            return Err("Резервная копия истории не прошла проверку.".into());
        }
        for table in [
            "listening_sessions",
            "favorites",
            "playlists",
            "playlist_items",
        ] {
            let query = format!("SELECT COUNT(*) FROM {table}");
            let count = |db: &Connection| {
                db.query_row(&query, [], |row| row.get::<_, u64>(0))
                    .map_err(database_error)
            };
            if count(&source)? != count(&copy)? {
                return Err("Резервная копия личных данных неполная.".into());
            }
        }
        file.keep().map_err(database_error)?;
        Ok(copy)
    }
}

pub(super) fn encode<T: serde::Serialize>(input: &T) -> Result<Vec<u8>, String> {
    serde_json::to_vec(input).map_err(database_error)
}
pub(super) fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    serde_json::from_slice(bytes)
        .map_err(|_| "Не удалось прочитать данные синхронизации FEOMS.".into())
}

fn next_clock(db: &Connection) -> Result<u64, String> {
    let clock = meta(db, "clock")?
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0)
        .checked_add(1)
        .filter(|&value| value <= i64::MAX as u64)
        .ok_or("Закончились номера операций.")?;
    set_meta(db, "clock", Some(&clock.to_string()))?;
    Ok(clock)
}

pub(super) fn observe_clock(db: &Connection, received: u64) -> Result<(), String> {
    let current = meta(db, "clock")?
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    if received > current {
        set_meta(db, "clock", Some(&received.to_string()))?;
    }
    Ok(())
}

pub(super) fn set_frontier(db: &Connection, writer: &str, seq: u64) -> Result<(), String> {
    db.execute(
        "INSERT INTO sync_frontier VALUES (?1,?2) ON CONFLICT(writer)
        DO UPDATE SET seq=excluded.seq",
        params![writer, seq],
    )
    .map_err(database_error)?;
    Ok(())
}

fn legacy(db: &Connection, account: &str) -> Result<(ImportPreview, Vec<Change>), String> {
    let mut preview = ImportPreview {
        account: account.into(),
        ..Default::default()
    };
    let mut changes = Vec::new();
    let portable = |source: &str| user_sync::portable_key(account, source);

    let mut stmt = db
        .prepare(
            "SELECT session_id, source_key, track_metadata, started_at, listened_ms
        FROM listening_sessions ORDER BY started_at, session_id",
        )
        .map_err(database_error)?;
    let mut rows = stmt.query([]).map_err(database_error)?;
    while let Some(row) = rows.next().map_err(database_error)? {
        let entry = listen_entry(row)?;
        if portable(&entry.source_key) {
            preview.listening_sessions += 1;
            changes.push(Change::Listen {
                id: entry.session_id,
                source: entry.source_key,
                track: Box::new(entry.track),
                started_at: entry.started_at,
                milliseconds: entry.listened_ms,
            });
        } else {
            preview.skipped += 1;
        }
    }

    let favorites = query_rows(
        db,
        "SELECT source_key, added_at FROM favorites ORDER BY source_key",
        [],
        |row| Ok((row.get::<_, String>(0)?, row.get(1)?)),
    )?;
    for (source, at) in favorites {
        if portable(&source) {
            preview.favorites += 1;
            changes.push(Change::Favorite {
                source,
                value: true,
                at,
            });
        } else {
            preview.skipped += 1;
        }
    }
    let playlists = query_rows(db, "SELECT id FROM playlists ORDER BY id", [], |row| {
        row.get::<_, String>(0)
    })?;
    for id in playlists {
        let Some(mut playlist) = load_playlist(db, &id)? else {
            continue;
        };
        let count = playlist.items.len();
        playlist.items.retain(|item| portable(&item.source_key));
        preview.skipped += count - playlist.items.len();
        if count > 0 && playlist.items.is_empty() {
            preview.skipped += 1;
            continue;
        }
        preview.playlists += 1;
        changes.push(Change::Playlist {
            id: id.clone(),
            name: Some(playlist.name),
            description: playlist.description,
            description_changed: true,
            created: playlist.created_at,
            updated: playlist.updated_at,
        });
        // One operation per legacy playlist preserves order and repeated occurrences.
        if !playlist.items.is_empty() {
            changes.push(Change::PlaylistOrder {
                id,
                updated: playlist.updated_at,
                edit: user_sync::OrderEdit::Add {
                    items: playlist.items,
                },
            });
        }
    }
    Ok((preview, changes))
}

impl Store for DeviceDatabase {
    fn active_account(&self) -> Result<Option<String>, String> {
        Ok(self
            .selected_lock()?
            .as_ref()
            .and_then(|db| db.identity())
            .map(|id| id.account.clone()))
    }

    fn preview(&self, account: &str) -> Result<ImportPreview, String> {
        let connection = self.lock()?;
        legacy(&connection, account).map(|(preview, _)| preview)
    }

    fn enable(&self, account: &str, import: bool) -> Result<(), String> {
        let mut selected = self.selected_lock()?;
        let replica = match selected
            .as_ref()
            .filter(|db| db.identity().is_some_and(|id| id.account == account))
        {
            Some(db) => db.clone(),
            None => self.open_replica(account)?,
        };
        if import && meta(&*replica.lock()?, IMPORTED)?.is_none() {
            let backup = self.verified_legacy_backup()?;
            let (_, changes) = legacy(&backup, account)?;
            let mut db = replica.lock()?;
            let tx = db.transaction().map_err(database_error)?;
            for change in changes {
                replica.record(&tx, change, true)?;
            }
            set_meta(&tx, IMPORTED, Some("1"))?;
            tx.commit().map_err(database_error)?;
        }
        self.set_meta(SELECTED, account)?;
        *selected = Some(replica);
        Ok(())
    }

    fn disable(&self) -> Result<(), String> {
        let mut selected = self.selected_lock()?;
        self.lock()?
            .execute("DELETE FROM app_meta WHERE key=?1", [SELECTED])
            .map_err(database_error)?;
        *selected = None;
        Ok(())
    }

    fn status(&self) -> Result<Status, String> {
        let db = self.personal_profile()?;
        if db.identity().is_none() {
            return Ok(Status::default());
        }
        let connection = db.lock()?;
        let pending_operations = connection
            .query_row(
                "SELECT (SELECT COUNT(*) FROM sync_ops WHERE applied=1 AND verified=0)
                + (SELECT COUNT(*) FROM sync_drafts)",
                [],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        let pending_downloads = connection
            .query_row(
                "SELECT (SELECT COUNT(*) FROM sync_inbox)
                + (SELECT COUNT(*) FROM sync_ops WHERE applied=0)",
                [],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        let repair = exchange::repair_status(&connection)?;
        Ok(Status {
            enabled: true,
            authorized: false,
            account: db.identity().map(|id| id.account.clone()),
            pending_operations,
            pending_downloads,
            last_sync: meta(&connection, "last_sync")?.and_then(|value| value.parse().ok()),
            repair_required: repair.is_some(),
            error: repair
                .or(meta(&connection, "error")?)
                .or(exchange::upgrade_status(&connection)?)
                .or(meta(&connection, "snapshot_error")?),
        })
    }

    fn sync(&self, remote: &dyn Remote, cancel: &AtomicBool, force: bool) -> Result<(), String> {
        let replica = self.personal_profile()?;
        exchange::sync(&replica, remote, cancel, force)
    }

    fn snapshot(&self, remote: &dyn Remote, cancel: &AtomicBool) -> Result<(), String> {
        let replica = self.personal_profile()?;
        exchange::snapshot(&replica, remote, cancel)
    }

    fn recover(&self, remote: &dyn Remote, cancel: &AtomicBool) -> Result<(), String> {
        let replica = self.personal_profile()?;
        exchange::recover(&replica, remote, cancel)
    }

    fn devices(&self) -> Result<Vec<DeviceResume>, String> {
        let replica = self.personal_profile()?;
        if replica.identity().is_none() {
            return Ok(Vec::new());
        }
        let db = replica.lock()?;
        let rows = query_rows(
            &db,
            "SELECT device, state FROM sync_resume ORDER BY device",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        let local = &replica.identity().unwrap().installation;
        rows.into_iter()
            .filter(|(device, _)| device != local)
            .map(|(installation, state)| {
                Ok(DeviceResume {
                    installation,
                    state: decode::<ResumeState>(state.as_bytes())?,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
