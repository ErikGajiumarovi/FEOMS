mod listening;
mod replica;
mod user_data;

use super::collection;
use crate::{
    application::ports::Collection,
    domain::{DriveFolder, Library},
};
use rusqlite::{params, Connection, Params, Row, TransactionBehavior};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

const DATABASE_FILE: &str = "listening.sqlite3";
const SCHEMA_VERSION: u32 = 5;
const SCHEMA_V3: &str =
    "CREATE TABLE IF NOT EXISTS app_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);";
const INITIAL_SCHEMA: &str = "
    CREATE TABLE active_library (
        singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
        folder TEXT,
        drive_metadata TEXT,
        skipped INTEGER NOT NULL CHECK (skipped >= 0)
    );
    CREATE TABLE active_tracks (
        position INTEGER PRIMARY KEY,
        metadata TEXT NOT NULL
    );
    CREATE TABLE listening_sessions (
        sequence INTEGER PRIMARY KEY,
        session_id TEXT NOT NULL UNIQUE,
        source_key TEXT NOT NULL,
        track_id TEXT NOT NULL,
        track_metadata TEXT NOT NULL,
        started_at INTEGER NOT NULL CHECK (started_at >= 0),
        listened_ms INTEGER NOT NULL CHECK (listened_ms > 0)
    );
    CREATE INDEX listening_sessions_latest ON listening_sessions (started_at DESC, sequence DESC);
";

#[derive(Clone)]
pub struct DeviceDatabase(Arc<Database>);

struct Database {
    profile: PathBuf,
    connection: Mutex<Connection>,
    selected: Mutex<Option<DeviceDatabase>>,
    replica: Option<replica::Identity>,
}

impl DeviceDatabase {
    pub fn open(profile: &Path) -> Result<Self, String> {
        let db = Self::open_database(profile, None)?;
        db.migrate_personal_copies()?;
        collection::remove_local_legacy_index(db.profile_dir())?;
        db.restore_replica_selection()?;
        Ok(db)
    }

    fn open_database(profile: &Path, replica: Option<replica::Identity>) -> Result<Self, String> {
        let profile = profile.canonicalize().map_err(database_error)?;
        let path = profile.join(DATABASE_FILE);
        #[cfg(unix)]
        {
            use std::{fs::OpenOptions, io::ErrorKind, os::unix::fs::OpenOptionsExt};
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(database_error(error)),
            }
        }
        let mut connection = Connection::open(path).map_err(database_error)?;
        connection
            .pragma_update(None, "foreign_keys", true)
            .map_err(database_error)?;
        Self::migrate(&mut connection, &profile)?;
        if replica.is_some() {
            replica::initialize(&mut connection)?;
        }
        Ok(Self(Arc::new(Database {
            profile,
            connection: Mutex::new(connection),
            selected: Mutex::new(None),
            replica,
        })))
    }

    fn migrate(connection: &mut Connection, profile: &Path) -> Result<(), String> {
        connection
            .pragma_update(None, "secure_delete", true)
            .map_err(database_error)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        let version: u32 = transaction
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(database_error)?;
        match version {
            SCHEMA_VERSION => return Ok(()),
            0 => {
                transaction
                    .execute_batch(INITIAL_SCHEMA)
                    .map_err(database_error)?;
                let library = collection::read_legacy_index(profile)?;
                if library.drive.is_some() {
                    let folder = collection::relative_drive_root(library.folder.as_deref())?;
                    write_library(&transaction, &library, Some(&folder))?;
                } else {
                    write_library(&transaction, &Library::default(), None)?;
                }
            }
            1..=4 => {}
            _ => return Err(format!("Неизвестная версия базы данных FEOMS: {version}.")),
        }
        if version < 2 {
            transaction
                .execute_batch(user_data::SCHEMA_V2)
                .map_err(database_error)?;
        }
        transaction
            .execute_batch(SCHEMA_V3)
            .map_err(database_error)?;
        if version < 4 {
            transaction
                .execute_batch(
                    "DROP TABLE IF EXISTS bookmarks;
                DELETE FROM active_tracks WHERE EXISTS
                    (SELECT 1 FROM active_library WHERE drive_metadata IS NULL);
                UPDATE active_library SET folder=NULL, skipped=0 WHERE drive_metadata IS NULL;
                DELETE FROM listening_sessions WHERE source_key NOT GLOB 'drive:*';
                DELETE FROM favorites WHERE source_key NOT GLOB 'drive:*';
                DELETE FROM playlist_items WHERE source_key NOT GLOB 'drive:*';
                WITH ordered AS (
                    SELECT item_id, row_number() OVER
                        (PARTITION BY playlist_id ORDER BY position, item_id) - 1 AS next_position
                    FROM playlist_items
                )
                UPDATE playlist_items SET position=ordered.next_position
                    FROM ordered WHERE ordered.item_id=playlist_items.item_id;
                DELETE FROM user_preferences WHERE key='resume'
                    AND coalesce(json_extract(value, '$.source_key'), '') NOT GLOB 'drive:*';
                -- Older artwork keys are hashes without a source prefix. The cache is rebuildable.
                DELETE FROM artwork_cache;",
                )
                .map_err(database_error)?;
            replica::retire_bookmarks(&transaction)?;
        }
        transaction
            .execute(
                "UPDATE user_preferences SET value=json_remove(value,'$.speed')
                 WHERE key='audio' AND json_valid(value) AND json_type(value,'$.speed') IS NOT NULL",
                [],
            )
            .map_err(database_error)?;
        replica::remove_playback_speed(&transaction)?;
        transaction
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(database_error)?;
        transaction.commit().map_err(database_error)
    }

    fn migrate_personal_copies(&self) -> Result<(), String> {
        let root = self.profile_dir().join("personal-sync");
        let entries = match fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(database_error(error)),
        };
        for entry in entries {
            let entry = entry.map_err(database_error)?;
            let kind = entry.file_type().map_err(database_error)?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let path = if kind.is_dir() && crate::application::user_sync::is_hash(&name) {
                entry.path().join(DATABASE_FILE)
            } else if kind.is_file()
                && name.starts_with("local-before-import-")
                && name.ends_with(".sqlite3")
            {
                entry.path()
            } else {
                continue;
            };
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() => {}
                Ok(_) => continue,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(database_error(error)),
            }
            let mut db =
                Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
                    .map_err(database_error)?;
            db.pragma_update(None, "foreign_keys", true)
                .map_err(database_error)?;
            Self::migrate(&mut db, path.parent().unwrap_or(self.profile_dir()))?;
        }
        Ok(())
    }

    pub fn database_path(&self) -> PathBuf {
        self.profile_dir().join(DATABASE_FILE)
    }

    pub fn profile_dir(&self) -> &Path {
        &self.0.profile
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.0.connection.lock().map_err(database_error)
    }
}

fn database_error(error: impl std::fmt::Display) -> String {
    format!("Ошибка базы данных FEOMS: {error}")
}

fn query_rows<T>(
    connection: &Connection,
    sql: &str,
    args: impl Params,
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, String> {
    let mut statement = connection.prepare(sql).map_err(database_error)?;
    let rows = statement.query_map(args, map).map_err(database_error)?;
    rows.collect::<rusqlite::Result<_>>()
        .map_err(database_error)
}

fn write_library(
    transaction: &rusqlite::Transaction<'_>,
    library: &Library,
    folder: Option<&Path>,
) -> Result<(), String> {
    let folder = folder
        .map(|path| path.to_str().ok_or("Некорректный путь к музыке."))
        .transpose()?;
    let drive_metadata = library
        .drive
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(database_error)?;
    transaction
        .execute(
            "INSERT INTO active_library (singleton, folder, drive_metadata, skipped)
             VALUES (1, ?1, ?2, ?3)
             ON CONFLICT (singleton) DO UPDATE SET
                folder = excluded.folder, drive_metadata = excluded.drive_metadata,
                skipped = excluded.skipped",
            params![folder, drive_metadata, library.skipped],
        )
        .map_err(database_error)?;
    transaction
        .execute("DELETE FROM active_tracks", [])
        .map_err(database_error)?;
    let mut insert = transaction
        .prepare("INSERT INTO active_tracks (position, metadata) VALUES (?1, ?2)")
        .map_err(database_error)?;
    for (position, track) in library.tracks.iter().enumerate() {
        let metadata = serde_json::to_string(track).map_err(database_error)?;
        insert
            .execute(params![position, metadata])
            .map_err(database_error)?;
    }
    Ok(())
}

impl Collection for DeviceDatabase {
    fn load(&self) -> Result<Library, String> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction().map_err(database_error)?;
        let (folder, drive_metadata, skipped): (Option<String>, Option<String>, usize) =
            transaction
                .query_row(
                    "SELECT folder, drive_metadata, skipped FROM active_library WHERE singleton = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .map_err(database_error)?;
        let drive: Option<DriveFolder> = drive_metadata
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(database_error)?;
        let mut folder = folder.map(PathBuf::from);
        if drive.is_some() {
            let relative = collection::relative_drive_root(folder.as_deref())?;
            folder = Some(self.0.profile.join(relative));
        }
        let mut statement = transaction
            .prepare("SELECT metadata FROM active_tracks ORDER BY position")
            .map_err(database_error)?;
        let mut rows = statement.query([]).map_err(database_error)?;
        let mut tracks = Vec::new();
        while let Some(row) = rows.next().map_err(database_error)? {
            let metadata: String = row.get(0).map_err(database_error)?;
            tracks.push(serde_json::from_str(&metadata).map_err(database_error)?);
        }
        Ok(Library {
            drive,
            folder,
            tracks,
            skipped,
        })
    }

    fn scan(&self, folder: &Path) -> Result<Library, String> {
        collection::scan(folder)
    }

    fn save(&self, library: &Library) -> Result<(), String> {
        let root = if library.drive.is_some() {
            let absolute = library.folder.as_deref().ok_or("Нет папки снимка.")?;
            let relative = absolute
                .strip_prefix(&self.0.profile)
                .map_err(|_| "Музыка Drive должна находиться в хранилище FEOMS.")?;
            Some(collection::relative_drive_root(Some(relative))?)
        } else if cfg!(test) {
            library.folder.clone()
        } else if library.folder.is_none() && library.tracks.is_empty() {
            None
        } else {
            return Err("Медиатека должна использовать коллекцию Google Drive.".into());
        };

        let mut connection = self.lock()?;
        let transaction = connection.transaction().map_err(database_error)?;
        write_library(&transaction, library, root.as_deref())?;
        transaction.commit().map_err(database_error)
    }

    fn resolve(&self, folder: &Path, id: &str) -> Result<PathBuf, String> {
        collection::resolve(folder, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        application::listening::{ListeningHistory, ListeningStore},
        domain::Track,
    };
    use std::fs;

    fn track(title: &str) -> Track {
        Track {
            id: "disc/track.flac".into(),
            title: title.into(),
            artist: Some("Artist".into()),
            album: Some("Album".into()),
            codec: "flac".into(),
            sample_rate_hz: Some(192_000),
            bitrate_bps: Some(4_000_000),
            bitrate_estimated: true,
            bit_depth: Some(24),
            channels: Some(2),
            duration_secs: Some(172.5),
            ..Track::default()
        }
    }

    fn drive() -> DriveFolder {
        DriveFolder {
            id: "folder-id".into(),
            name: "Music".into(),
            downloaded: 2,
            reused: 0,
            removed: 1,
        }
    }

    #[test]
    fn retired_legacy_folder_index_is_removed_without_touching_music() {
        let profile = tempfile::tempdir().unwrap();
        let folder = profile.path().join("music");
        fs::create_dir(&folder).unwrap();
        let original = folder.join("track.flac");
        fs::write(&original, b"original").unwrap();
        let library = Library {
            folder: Some(folder),
            tracks: vec![track("Local")],
            ..Library::default()
        };
        let legacy_path = profile.path().join("library.json");
        fs::write(&legacy_path, serde_json::to_vec(&library).unwrap()).unwrap();
        let store = DeviceDatabase::open(profile.path()).unwrap();
        assert!(store.load().unwrap().tracks.is_empty());
        assert!(!legacy_path.exists());
        assert_eq!(fs::read(original).unwrap(), b"original");
    }

    #[test]
    fn failed_migration_rolls_back_and_retries() {
        let profile = tempfile::tempdir().unwrap();
        let legacy_path = profile.path().join("library.json");
        let mut legacy = Library {
            folder: Some(PathBuf::from("drive/../outside")),
            drive: Some(drive()),
            tracks: vec![track("Recovered")],
            skipped: 0,
        };
        let invalid = serde_json::to_vec(&legacy).unwrap();
        fs::write(&legacy_path, &invalid).unwrap();
        assert!(DeviceDatabase::open(profile.path()).is_err());
        assert_eq!(fs::read(&legacy_path).unwrap(), invalid);

        let connection = Connection::open(profile.path().join(DATABASE_FILE)).unwrap();
        let version: u32 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 0);
        let tables: u32 = connection
            .query_row("SELECT COUNT(*) FROM sqlite_schema", [], |row| row.get(0))
            .unwrap();
        assert_eq!(tables, 0);
        drop(connection);

        legacy.folder = Some(PathBuf::from("drive/cache"));
        fs::write(&legacy_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let store = DeviceDatabase::open(profile.path()).unwrap();
        assert_eq!(store.load().unwrap().tracks, legacy.tracks);
        assert_eq!(store.load().unwrap().drive, legacy.drive);
    }

    #[test]
    fn drive_root_follows_relocated_profile_and_resolves_cached_track() {
        let parent = tempfile::tempdir().unwrap();
        let old_profile = parent.path().join("old");
        let original = track("Offline");
        let root = PathBuf::from("drive/snapshot");
        let old_root = old_profile.join(&root);
        fs::create_dir_all(old_root.join("disc")).unwrap();
        fs::write(old_root.join(&original.id), b"cached audio").unwrap();
        let mut library = Library {
            folder: Some(root.join("./")),
            drive: Some(drive()),
            tracks: vec![original.clone()],
            skipped: 1,
        };
        fs::write(
            old_profile.join("library.json"),
            serde_json::to_vec(&library).unwrap(),
        )
        .unwrap();

        let store = DeviceDatabase::open(&old_profile).unwrap();
        assert_eq!(
            store.load().unwrap().folder,
            Some(old_root.canonicalize().unwrap())
        );
        library.folder = Some(old_root.canonicalize().unwrap());
        store.save(&library).unwrap();
        drop(store);

        let new_profile = parent.path().join("new");
        fs::rename(&old_profile, &new_profile).unwrap();
        let store = DeviceDatabase::open(&new_profile).unwrap();
        let loaded = store.load().unwrap();
        let relocated = loaded.folder.unwrap();
        assert_eq!(relocated, new_profile.canonicalize().unwrap().join(&root));
        assert_eq!(loaded.drive, library.drive);
        assert_eq!(loaded.skipped, 1);
        assert_eq!(loaded.tracks, library.tracks);
        assert_eq!(
            store.resolve(&relocated, &original.id).unwrap(),
            relocated.join(&original.id)
        );
    }

    #[test]
    fn failed_replacement_preserves_previous_snapshot() {
        let profile = tempfile::tempdir().unwrap();
        let store = DeviceDatabase::open(profile.path()).unwrap();
        let mut library = Library {
            folder: Some(profile.path().join("old")),
            tracks: vec![track("Old")],
            ..Library::default()
        };
        store.save(&library).unwrap();
        store
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_second_track BEFORE INSERT ON active_tracks
                 WHEN NEW.position = 1 BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
            )
            .unwrap();
        library.folder = Some(profile.path().join("new"));
        library.tracks = vec![track("New"), track("Second")];
        assert!(store.save(&library).is_err());
        let previous = store.load().unwrap();
        assert_eq!(previous.folder, Some(profile.path().join("old")));
        assert_eq!(previous.tracks, vec![track("Old")]);

        store
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER reject_second_track")
            .unwrap();
        store.save(&library).unwrap();
        assert_eq!(store.load().unwrap().tracks, library.tracks);
    }

    #[test]
    fn absolute_checkpoints_are_idempotent_and_keep_first_metadata() {
        let profile = tempfile::tempdir().unwrap();
        let store = DeviceDatabase::open(profile.path()).unwrap();
        let clone = store.clone();
        let first = track("First title");
        let renamed = track("Renamed");
        store.checkpoint("zero", "local:a", &first, 1, 0).unwrap();
        assert_eq!(store.history(0, 5).unwrap(), ListeningHistory::default());

        store
            .save(&Library {
                tracks: vec![first.clone()],
                ..Library::default()
            })
            .unwrap();
        store.checkpoint("one", "local:a", &first, 7, 10).unwrap();
        clone.checkpoint("one", "local:a", &first, 7, 10).unwrap();
        clone.checkpoint("one", "local:a", &renamed, 7, 25).unwrap();
        store.checkpoint("one", "local:a", &first, 7, 17).unwrap();
        assert!(store.checkpoint("one", "local:b", &first, 7, 40).is_err());
        store.checkpoint("two", "local:b", &renamed, 7, 50).unwrap();
        store
            .checkpoint("older", "local:b", &renamed, 3, 5)
            .unwrap();
        store.save(&Library::default()).unwrap();
        drop((store, clone));

        let store = DeviceDatabase::open(profile.path()).unwrap();
        assert!(store.load().unwrap().tracks.is_empty());
        let history = store.history(0, 2).unwrap();
        assert_eq!(history.total_ms, 80);
        assert_eq!(history.total_sessions, 3);
        assert_eq!(history.entries.len(), 2);
        assert_eq!(history.entries[0].session_id, "two");
        assert_eq!(history.entries[0].source_key, "local:b");
        assert_eq!(history.entries[0].track, renamed);
        assert_eq!(history.entries[1].session_id, "one");
        assert_eq!(history.entries[1].source_key, "local:a");
        assert_eq!(history.entries[1].track, first);
        assert_eq!(history.entries[1].started_at, 7);
        assert_eq!(history.entries[1].listened_ms, 25);

        let second_page = store.history(2, 2).unwrap();
        assert_eq!((second_page.total_ms, second_page.total_sessions), (80, 3));
        assert_eq!(second_page.entries.len(), 1);
        assert_eq!(second_page.entries[0].session_id, "older");
        assert!(store.history(3, 2).unwrap().entries.is_empty());
        assert!(store.history(0, 0).unwrap().entries.is_empty());
    }

    #[test]
    fn profiles_keep_libraries_and_listening_histories_separate() {
        let left_profile = tempfile::tempdir().unwrap();
        let right_profile = tempfile::tempdir().unwrap();
        let left = DeviceDatabase::open(left_profile.path()).unwrap();
        let right = DeviceDatabase::open(right_profile.path()).unwrap();
        left.save(&Library {
            tracks: vec![track("Left")],
            ..Library::default()
        })
        .unwrap();
        left.checkpoint("same-id", "local:left", &track("Left"), 1, 10)
            .unwrap();
        right
            .checkpoint("same-id", "local:right", &track("Right"), 1, 20)
            .unwrap();
        assert_eq!(left.load().unwrap().tracks, vec![track("Left")]);
        assert!(right.load().unwrap().tracks.is_empty());
        assert_eq!(left.history(0, 1).unwrap().entries[0].track.title, "Left");
        assert_eq!(right.history(0, 1).unwrap().entries[0].track.title, "Right");
        assert_eq!(left.history(0, 1).unwrap().total_ms, 10);
        assert_eq!(right.history(0, 1).unwrap().total_ms, 20);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let permissions = fs::metadata(left_profile.path().join(DATABASE_FILE))
                .unwrap()
                .permissions();
            assert_eq!(permissions.mode() & 0o777, 0o600);
        }
    }
}

#[cfg(test)]
#[path = "database/wave1_tests.rs"]
mod wave1_tests;
