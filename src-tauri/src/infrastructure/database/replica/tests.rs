use super::*;
use crate::application::{
    listening::ListeningStore,
    store::ItemMove,
    user_sync::{ChangesPage, Listing, RemoteItem},
};
use crate::domain::Track;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::collections::BTreeMap;
use std::sync::Mutex;

type Files = BTreeMap<String, (Vec<u8>, bool)>;

#[derive(Default)]
struct CloudData {
    files: Files,
    changes: Vec<(String, bool, bool)>,
    creations: usize,
    fail_response_after_create: bool,
    fail_manifest_response: bool,
    fail_next_read: Option<String>,
}

struct MockDrive {
    account: String,
    data: Mutex<CloudData>,
}

impl MockDrive {
    fn new(tag: &[u8]) -> Self {
        Self {
            account: user_sync::digest(tag),
            data: Mutex::new(CloudData::default()),
        }
    }

    fn remove_file(&self, id: &str) {
        let mut data = self.data.lock().unwrap();
        if let Some((_, part)) = data.files.remove(id) {
            data.changes.push((id.into(), true, part));
        }
    }
}

impl Remote for MockDrive {
    fn account(&self) -> &str {
        &self.account
    }
    fn new_id(&self) -> Result<String, String> {
        Ok(Uuid::new_v4().to_string())
    }
    fn start_cursor(&self) -> Result<String, String> {
        Ok(self.data.lock().unwrap().changes.len().to_string())
    }
    fn list(&self, token: Option<&str>) -> Result<Listing, String> {
        let data = self.data.lock().unwrap();
        // Simulate Drive's empty intermediate page and non-causal object order.
        if token.is_none() {
            return Ok(Listing {
                items: Vec::new(),
                next: Some("files".into()),
            });
        }
        let items = data
            .files
            .iter()
            .rev()
            .map(|(id, (_, part))| RemoteItem {
                id: id.clone(),
                removed: false,
                part: *part,
            })
            .collect();
        Ok(Listing { items, next: None })
    }
    fn changes(&self, token: &str) -> Result<Option<ChangesPage>, String> {
        let data = self.data.lock().unwrap();
        let index: usize = token.parse().map_err(|_| "invalid cursor".to_owned())?;
        if index > data.changes.len() {
            return Ok(None);
        }
        let items = data.changes[index..]
            .iter()
            .map(|(id, removed, part)| RemoteItem {
                id: id.clone(),
                removed: *removed,
                part: *part,
            })
            .collect();
        Ok(Some(ChangesPage {
            items,
            next: data.changes.len().to_string(),
            complete: true,
        }))
    }
    fn read(&self, id: &str) -> Result<Option<Vec<u8>>, String> {
        if !crate::application::drive::valid_file_id(id) {
            return Err("invalid Drive file ID".into());
        }
        let mut data = self.data.lock().unwrap();
        if data.fail_next_read.as_deref() == Some(id) {
            data.fail_next_read = None;
            return Err("lost network before confirmation".into());
        }
        Ok(data.files.get(id).map(|(bytes, _)| bytes.clone()))
    }
    fn create(&self, id: &str, bytes: &[u8], part: bool) -> Result<(), String> {
        let mut data = self.data.lock().unwrap();
        if let Some((existing, _)) = data.files.get(id) {
            assert_eq!(existing, bytes, "prepared upload bytes changed");
            return Ok(());
        }
        data.creations += 1;
        data.files.insert(id.into(), (bytes.to_vec(), part));
        data.changes.push((id.into(), false, part));
        let manifest = !part
            && bytes.starts_with(b"{")
            && decode::<user_sync::Document>(bytes)
                .is_ok_and(|doc| matches!(doc.contents, user_sync::Contents::Manifest { .. }));
        if std::mem::take(&mut data.fail_response_after_create)
            || (manifest && std::mem::take(&mut data.fail_manifest_response))
        {
            data.fail_next_read = Some(id.into());
            return Err("response lost".into());
        }
        Ok(())
    }
}

fn peer(drive: &MockDrive) -> (tempfile::TempDir, DeviceDatabase) {
    let dir = tempfile::tempdir().unwrap();
    let db = DeviceDatabase::open(dir.path()).unwrap();
    db.enable(drive.account(), false).unwrap();
    (dir, db)
}

fn sync(db: &DeviceDatabase, drive: &MockDrive) {
    db.sync(drive, &AtomicBool::new(false), true).unwrap();
}

fn track(drive: &MockDrive, title: &str) -> Track {
    Track {
        id: format!(
            "tracks/{}/{}",
            drive.account,
            user_sync::digest(title.as_bytes())
        ),
        title: title.into(),
        ..Track::default()
    }
}

fn source(track: &Track) -> String {
    format!("drive:{}", track.id)
}

fn occurrence(track: &Track) -> crate::application::store::StoredPlaylistItem {
    crate::application::store::StoredPlaylistItem {
        item_id: Uuid::new_v4().to_string(),
        source_key: source(track),
        track_id: track.id.clone(),
        added_at: 100,
        fallback_title: track.title.clone(),
        fallback_artist: None,
        fallback_album: None,
    }
}

#[test]
fn restart_after_commit_uses_the_same_id_and_retains_the_local_profile() {
    let drive = MockDrive::new(b"account");
    let dir = tempfile::tempdir().unwrap();
    let local = DeviceDatabase::open(dir.path()).unwrap();
    let key = source(&track(&drive, "Original"));
    local.set_favorite(&key, true, 1).unwrap();
    let preview = local.preview(drive.account()).unwrap();
    assert_eq!(preview.favorites, 1);
    local.enable(drive.account(), true).unwrap();
    drive.data.lock().unwrap().fail_response_after_create = true;
    assert!(local.sync(&drive, &AtomicBool::new(false), true).is_err());
    assert_eq!(local.status().unwrap().pending_operations, 1);
    let writer = local.personal_profile().unwrap().identity().unwrap().writer;
    drop(local);
    let restored = DeviceDatabase::open(dir.path()).unwrap();
    assert_ne!(
        restored
            .personal_profile()
            .unwrap()
            .identity()
            .unwrap()
            .writer,
        writer
    );
    sync(&restored, &drive);
    assert_eq!(restored.status().unwrap().pending_operations, 0);
    assert_eq!(drive.data.lock().unwrap().creations, 1);
    let (_other_dir, other) = peer(&drive);
    sync(&other, &drive);
    assert!(other.is_favorite(&key).unwrap());
    other.set_favorite(&key, false, 2).unwrap();
    sync(&other, &drive);
    sync(&restored, &drive);
    assert!(!restored.is_favorite(&key).unwrap());
    restored.disable().unwrap();
    assert!(restored.is_favorite(&key).unwrap());
}

#[test]
fn repeated_toggle_request_has_one_effect_and_replica_cannot_write_another_account() {
    let drive = MockDrive::new(b"A");
    let other_account = MockDrive::new(b"B");
    let (_dir, db) = peer(&drive);
    let key = source(&track(&drive, "Original"));
    let retry = Uuid::new_v4().to_string();
    assert!(db.toggle_favorite(&key, 1, Some(&retry)).unwrap());
    assert!(db.toggle_favorite(&key, 2, Some(&retry)).unwrap());
    assert_eq!(db.status().unwrap().pending_operations, 1);
    assert!(db
        .sync(&other_account, &AtomicBool::new(false), true)
        .is_err());
    assert_eq!(other_account.data.lock().unwrap().creations, 0);
    sync(&db, &drive);
    assert_eq!(drive.data.lock().unwrap().creations, 1);
}

#[test]
fn restoring_an_older_resume_draft_does_not_republish_it() {
    check_restored_resume(false);
}

#[test]
fn restoring_an_older_synced_resume_refreshes_the_local_preference() {
    check_restored_resume(true);
}

fn check_restored_resume(sync_before_backup: bool) {
    let drive = MockDrive::new(b"A");
    let (dir, db) = peer(&drive);
    let track = track(&drive, "Resume");
    let mut resume = ResumeState {
        source_key: source(&track),
        track_id: track.id,
        position_secs: 20.0,
        updated_at: 100,
    };
    db.save_resume_state(Some(&resume)).unwrap();
    if sync_before_backup {
        sync(&db, &drive);
    }
    let db_path = db.personal_profile().unwrap().database_path();
    let older = dir.path().join("old.sqlite3");
    db.personal_profile()
        .unwrap()
        .lock()
        .unwrap()
        .backup("main", &older, None)
        .unwrap();
    resume.position_secs = 90.0;
    resume.updated_at = 101;
    db.save_resume_state(Some(&resume)).unwrap();
    sync(&db, &drive);
    let (_peer_dir, other) = peer(&drive);
    sync(&other, &drive);
    assert_eq!(other.devices().unwrap()[0].state, resume);

    drop(db);
    let mut restored = Connection::open(db_path).unwrap();
    restored
        .restore("main", &older, None::<fn(rusqlite::backup::Progress)>)
        .unwrap();
    drop(restored);
    let db = DeviceDatabase::open(dir.path()).unwrap();
    sync(&db, &drive);
    sync(&other, &drive);
    assert_eq!(other.devices().unwrap()[0].state, resume);
    assert_eq!(db.load_resume_state().unwrap(), Some(resume));
}

#[test]
fn device_volume_changes_do_not_copy_account_controls_into_the_local_profile() {
    use crate::domain::AudioSettings;

    let drive = MockDrive::new(b"A");
    let (_dir, db) = peer(&drive);
    let mut settings = db.load_audio_settings().unwrap();
    settings.repeat_mode = crate::domain::RepeatMode::All;
    db.save_audio_controls(
        &settings,
        Change::Controls {
            legacy_speed: Some(1.5),
            repeat: Some(settings.repeat_mode),
            shuffle: None,
        },
    )
    .unwrap();
    settings = db.load_audio_settings().unwrap();
    assert_eq!(settings.repeat_mode, crate::domain::RepeatMode::All);
    assert!(serde_json::to_value(&settings)
        .unwrap()
        .get("speed")
        .is_none());
    let replica = db.personal_profile().unwrap();
    assert_eq!(
        replica
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sync_fields WHERE kind='controls' AND id='speed'",
                [],
                |row| row.get::<_, u64>(0)
            )
            .unwrap(),
        0
    );
    settings.volume = 0.75;
    db.save_audio_settings(&settings).unwrap();
    assert_eq!(db.load_audio_settings().unwrap(), settings);
    db.disable().unwrap();
    assert_eq!(
        db.load_audio_settings().unwrap(),
        AudioSettings {
            volume: 0.75,
            ..AudioSettings::default()
        }
    );
}

#[test]
fn rejecting_an_imported_playlist_item_reverts_both_the_playlist_and_its_outbox() {
    let drive = MockDrive::new(b"A");
    let other = MockDrive::new(b"B");
    let (_dir, db) = peer(&drive);
    let id = Uuid::new_v4().to_string();
    let item = occurrence(&track(&other, "Song"));
    assert!(db
        .create_playlist_with_items(&id, "Import", None, &[item], 1)
        .is_err());
    assert!(db.get_playlist(&id).unwrap().is_none());
    assert_eq!(db.status().unwrap().pending_operations, 0);
}

#[test]
fn deleting_a_listen_suppresses_late_progress_and_keeps_other_sessions() {
    let drive = MockDrive::new(b"A");
    let (_a_dir, a) = peer(&drive);
    let (_b_dir, b) = peer(&drive);
    let track = track(&drive, "Song");
    let known = Uuid::new_v4().to_string();
    let unseen = Uuid::new_v4().to_string();
    let key = source(&track);

    a.checkpoint(&known, &key, &track, 1, 100).unwrap();
    a.checkpoint(&known, &key, &track, 1, 10).unwrap();
    sync(&a, &drive);
    sync(&b, &drive);
    assert_eq!(b.history(0, 10).unwrap().total_ms, 100);
    assert!(b.delete_session(&known).unwrap());
    a.checkpoint(&known, &key, &track, 1, 999).unwrap();
    a.checkpoint(&unseen, &key, &track, 2, 500).unwrap();
    sync(&a, &drive);
    sync(&b, &drive);
    sync(&a, &drive);
    assert!(a.session_deleted(&known).unwrap());
    a.checkpoint(&known, &key, &track, 1, 1_000).unwrap();
    assert_eq!(a.history(0, 10).unwrap(), b.history(0, 10).unwrap());
    let result = b.history(0, 10).unwrap();
    assert_eq!((result.total_sessions, result.total_ms), (1, 500));
    assert_eq!(result.entries[0].session_id, unseen);
}

#[test]
fn independent_playlist_fields_and_anchored_moves_converge() {
    let drive = MockDrive::new(b"A");
    let (_a_dir, a) = peer(&drive);
    let (_b_dir, b) = peer(&drive);
    let playlist = Uuid::new_v4().to_string();
    let items: Vec<_> = ["1", "2", "3"]
        .iter()
        .map(|title| occurrence(&track(&drive, title)))
        .collect();
    a.create_playlist(&playlist, "Playlist", None, 100).unwrap();
    a.add_playlist_items(&playlist, &items, 100).unwrap();
    sync(&a, &drive);
    sync(&b, &drive);
    a.update_playlist(&playlist, "New name", None, 101).unwrap();
    b.update_playlist(&playlist, "Playlist", Some("New description"), 102)
        .unwrap();
    a.reorder_playlist_item(
        &playlist,
        ItemMove {
            from: Some(0),
            to: Some(2),
            item_id: None,
            delta: None,
        },
        103,
    )
    .unwrap();
    b.remove_playlist_item(&playlist, &items[0].item_id, 104)
        .unwrap();
    sync(&a, &drive);
    sync(&b, &drive);
    sync(&a, &drive);
    let merged = a.get_playlist(&playlist).unwrap().unwrap();
    assert_eq!(merged, b.get_playlist(&playlist).unwrap().unwrap());
    assert_eq!(merged.name, "New name");
    assert_eq!(merged.description.as_deref(), Some("New description"));
    assert_eq!(merged.items, items[1..]);
}

#[test]
fn multipart_publication_and_sqlite_snapshot_recover_a_clean_replica() {
    check_lost_part_recovery(false);
}

#[test]
fn losing_a_part_after_the_manifest_acknowledgement_was_lost_allows_recovery() {
    check_lost_part_recovery(true);
}

fn check_lost_part_recovery(lose_manifest_response: bool) {
    let drive = MockDrive::new(b"profile");
    let (_dir, a) = peer(&drive);
    let playlist = Uuid::new_v4().to_string();
    let track = track(&drive, "Large shared playlist");
    a.create_playlist(&playlist, "Large playlist", None, 100)
        .unwrap();
    sync(&a, &drive);
    let items: Vec<_> = (0..52)
        .map(|_| {
            let mut item = occurrence(&track);
            let unique_bytes: Vec<u8> = (0..3_000)
                .flat_map(|_| *Uuid::new_v4().as_bytes())
                .collect();
            item.fallback_title = STANDARD.encode(unique_bytes);
            item
        })
        .collect();
    a.add_playlist_items(&playlist, &items, 101).unwrap();
    if lose_manifest_response {
        drive.data.lock().unwrap().fail_manifest_response = true;
        assert!(a.sync(&drive, &AtomicBool::new(false), true).is_err());
        assert!(!a.status().unwrap().repair_required);
    } else {
        sync(&a, &drive);
    }
    let missing_part = {
        let cloud = drive.data.lock().unwrap();
        cloud
            .files
            .iter()
            .find(|(_, (_, part))| *part)
            .unwrap()
            .0
            .clone()
    };
    drive.remove_file(&missing_part);
    let (_b_dir, b) = peer(&drive);
    sync(&b, &drive);
    assert!(b.get_playlist(&playlist).unwrap().unwrap().items.is_empty());
    assert!(a.sync(&drive, &AtomicBool::new(false), true).is_err());
    assert!(a.status().unwrap().repair_required);
    drive.data.lock().unwrap().fail_response_after_create = true;
    assert!(a.recover(&drive, &AtomicBool::new(false)).is_err());
    assert!(a.status().unwrap().repair_required);
    a.recover(&drive, &AtomicBool::new(false)).unwrap();
    assert!(!a.status().unwrap().repair_required);
    sync(&b, &drive);
    assert_eq!(b.get_playlist(&playlist).unwrap().unwrap().items, items);
    assert_eq!(b.status().unwrap().pending_downloads, 0);
    let (_fresh_dir, fresh) = peer(&drive);
    sync(&fresh, &drive);
    sync(&fresh, &drive);
    assert_eq!(fresh.get_playlist(&playlist).unwrap().unwrap().items, items);
    assert_eq!(fresh.status().unwrap().pending_downloads, 0);
}

#[test]
fn a_corrupt_published_document_does_not_hide_its_recovery_snapshot() {
    check_replaced_document(|_| b"invalid JSON".to_vec(), false);
}

#[test]
fn a_manifest_with_an_invalid_part_id_does_not_hide_its_recovery_snapshot() {
    check_replaced_document(
        |account| {
            encode(&user_sync::Document {
                account: account.into(),
                version: user_sync::VERSION,
                contents: user_sync::Contents::Manifest {
                    sha256: user_sync::digest(b"x"),
                    size: 1,
                    parts: vec![user_sync::Part {
                        id: "bad/id".into(),
                        sha256: user_sync::digest(b"x"),
                    }],
                },
            })
            .unwrap()
        },
        false,
    );
}

#[test]
fn incompatible_package_shows_the_upgrade_until_its_replacement_is_verified() {
    check_replaced_document(
        |account| {
            encode(&user_sync::Document {
                account: account.into(),
                version: user_sync::VERSION + 1,
                contents: user_sync::Contents::Operations {
                    operations: Vec::new(),
                },
            })
            .unwrap()
        },
        true,
    );
}

fn check_replaced_document(corrupt: impl FnOnce(&str) -> Vec<u8>, upgrade: bool) {
    let drive = MockDrive::new(b"damaged");
    let (_dir, a) = peer(&drive);
    let key = source(&track(&drive, "Recovered favorite"));
    drive
        .create(
            "000-corrupt",
            &encode(&user_sync::Document {
                account: drive.account.clone(),
                version: user_sync::VERSION,
                contents: user_sync::Contents::Operations {
                    operations: vec![Operation {
                        writer: Uuid::new_v4(),
                        seq: 1,
                        clock: 1,
                        imported: false,
                        change: Change::Favorite {
                            source: key.clone(),
                            value: true,
                            at: 1,
                        },
                    }],
                },
            })
            .unwrap(),
            false,
        )
        .unwrap();
    sync(&a, &drive);
    {
        let mut cloud = drive.data.lock().unwrap();
        cloud.files.get_mut("000-corrupt").unwrap().0 = corrupt(drive.account());
        cloud.changes.push(("000-corrupt".into(), false, false));
    }
    let (_observer_dir, observer) = peer(&drive);
    sync(&observer, &drive);
    let pending = observer.status().unwrap();
    assert_eq!(pending.pending_downloads, 1);
    assert_eq!(
        pending
            .error
            .is_some_and(|error| error.contains("обновить FEOMS")),
        upgrade
    );
    if upgrade {
        drive.remove_file("000-corrupt");
        sync(&observer, &drive);
        let removed = observer.status().unwrap();
        assert_eq!(removed.pending_downloads, 0);
        assert!(removed
            .error
            .is_some_and(|error| error.contains("обновить FEOMS")));
    }
    assert!(a.sync(&drive, &AtomicBool::new(false), true).is_err());
    a.recover(&drive, &AtomicBool::new(false)).unwrap();
    sync(&observer, &drive);
    assert!(!observer
        .status()
        .unwrap()
        .error
        .is_some_and(|error| error.contains("обновить FEOMS")));
    let (_fresh_dir, fresh) = peer(&drive);
    sync(&fresh, &drive);
    assert!(fresh.is_favorite(&key).unwrap());
    assert_eq!(fresh.status().unwrap().pending_downloads, 0);
}

#[test]
fn migrating_and_replaying_old_bookmarks_retires_their_content_without_a_gap() {
    use crate::application::user_sync::{Contents, Document, LegacyBookmark};

    let drive = MockDrive::new(b"retired");
    let (dir, db) = peer(&drive);
    let replica = db.personal_profile().unwrap();
    let track = track(&drive, "Cloud favorite");
    let source = source(&track);
    let writer = replica.identity().unwrap().writer;
    let bookmark = LegacyBookmark {
        id: Uuid::new_v4().to_string(),
        source_key: source.clone(),
        track_id: track.id,
        position_secs: 0.011000000000000221,
        label: "Original private label".into(),
        created_at: 1,
    };
    let op = Operation {
        writer,
        seq: 1,
        clock: 1,
        imported: false,
        change: Change::LegacyBookmark { bookmark },
    };
    let original = encode(&op).unwrap();
    let old_package = encode(&Document {
        account: drive.account.clone(),
        version: 1,
        contents: Contents::Operations {
            operations: vec![
                op,
                Operation {
                    writer,
                    seq: 2,
                    clock: 2,
                    imported: false,
                    change: Change::Favorite {
                        source: source.clone(),
                        value: true,
                        at: 2,
                    },
                },
            ],
        },
    })
    .unwrap();
    drive.create("old-bookmark", &old_package, false).unwrap();
    {
        let db = replica.lock().unwrap();
        db.pragma_update(None, "user_version", 3).unwrap();
        db.execute_batch(
            "CREATE TABLE bookmarks (label TEXT);
            INSERT INTO bookmarks VALUES ('Original private label');
            INSERT INTO sync_rank VALUES ('bookmark','old','obsolete');
            INSERT INTO sync_deleted VALUES ('bookmark','old');",
        )
        .unwrap();
        db.execute(
            "INSERT INTO sync_ops VALUES (?1,1,1,?2,1,0)",
            params![writer.to_string(), original],
        )
        .unwrap();
        db.execute(
            "INSERT INTO sync_frontier VALUES (?1,1)",
            [writer.to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO sync_upload VALUES (1,'old-staging',?1,1,1,?2,?2)",
            params![writer.to_string(), old_package],
        )
        .unwrap();
    }
    drop(replica);
    drop(db);

    let db = DeviceDatabase::open(dir.path()).unwrap();
    let replica = db.personal_profile().unwrap();
    {
        let db = replica.lock().unwrap();
        let retired: Vec<u8> = db
            .query_row("SELECT bytes FROM sync_ops WHERE seq=1", [], |row| {
                row.get(0)
            })
            .unwrap();
        let op: Operation = decode(&retired).unwrap();
        assert!(
            matches!(op.change, Change::Retired { sha256 } if sha256 == user_sync::digest(&original))
        );
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM sync_upload", [], |row| row
                .get::<_, u64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM sqlite_schema WHERE name='bookmarks'",
                [],
                |row| row.get::<_, u64>(0)
            )
            .unwrap(),
            0
        );
    }
    sync(&db, &drive);
    assert!(db.is_favorite(&source).unwrap());
    db.snapshot(&drive, &AtomicBool::new(false)).unwrap();
    let (_fresh_dir, fresh) = peer(&drive);
    sync(&fresh, &drive);
    assert!(fresh.is_favorite(&source).unwrap());
    for profile in [&db, &fresh] {
        assert!(!profile.status().unwrap().repair_required);
        let replica = profile.personal_profile().unwrap();
        let db = replica.lock().unwrap();
        let types = query_rows(
            &db,
            "SELECT json_extract(CAST(bytes AS TEXT),'$.change.type') FROM sync_ops ORDER BY seq",
            [],
            |row| row.get::<_, String>(0),
        )
        .unwrap();
        assert_eq!(types, ["retired", "favorite"]);
    }
    assert_eq!(drive.read("old-bookmark").unwrap().unwrap(), old_package);
}

#[test]
fn explicit_snapshot_reports_an_incomplete_inbox_before_publishing() {
    let drive = MockDrive::new(b"snapshot");
    let (_dir, db) = peer(&drive);
    let local = source(&track(&drive, "Offline favorite"));
    db.set_favorite(&local, true, 1).unwrap();
    let writer = Uuid::new_v4();
    for seq in 1..=user_sync::MAX_FILES_PER_TICK as u64 + 1 {
        let document = user_sync::Document {
            version: user_sync::VERSION,
            account: drive.account.clone(),
            contents: user_sync::Contents::Operations {
                operations: vec![Operation {
                    writer,
                    seq,
                    clock: seq,
                    imported: false,
                    change: Change::Favorite {
                        source: source(&track(&drive, &format!("Remote {seq}"))),
                        value: true,
                        at: seq,
                    },
                }],
            },
        };
        drive
            .create(
                &format!("batch-{seq:03}"),
                &encode(&document).unwrap(),
                false,
            )
            .unwrap();
    }
    let before = drive.data.lock().unwrap().creations;
    assert!(db.snapshot(&drive, &AtomicBool::new(false)).is_err());
    assert_eq!(drive.data.lock().unwrap().creations, before);
    db.snapshot(&drive, &AtomicBool::new(false)).unwrap();
    assert_eq!(db.status().unwrap().pending_operations, 0);
    assert!(db.is_favorite(&local).unwrap());
}

#[test]
fn cloned_outbox_replays_canonical_operations_with_a_new_writer() {
    let drive = MockDrive::new(b"profile");
    let (original_dir, original) = peer(&drive);
    let track_a = track(&drive, "A");
    let track_b = track(&drive, "B");
    let a_key = source(&track_a);
    let b_key = source(&track_b);
    original.set_favorite(&a_key, true, 1).unwrap();

    let (clone_dir, clone_empty) = peer(&drive);
    let clone_path = clone_empty.personal_profile().unwrap().database_path();
    drop(clone_empty);
    fs::copy(
        original_dir.path().join("personal-sync/installation-id"),
        clone_dir.path().join("personal-sync/installation-id"),
    )
    .unwrap();
    let original_replica = original.personal_profile().unwrap();
    original_replica
        .lock()
        .unwrap()
        .backup("main", clone_path, None)
        .unwrap();
    let cloned = DeviceDatabase::open(clone_dir.path()).unwrap();
    let cloned_replica = cloned.personal_profile().unwrap();
    let original_id = original_replica.identity().unwrap();
    let cloned_id = cloned_replica.identity().unwrap();
    assert_ne!(original_id.writer, cloned_id.writer);
    assert_ne!(original_id.installation, cloned_id.installation);
    original.set_favorite(&b_key, true, 2).unwrap();
    cloned.set_favorite(&a_key, false, 3).unwrap();
    sync(&original, &drive);
    sync(&cloned, &drive);
    sync(&original, &drive);
    assert_eq!(original.list_favorites().unwrap(), vec![(b_key, 2)]);
    assert_eq!(
        original.list_favorites().unwrap(),
        cloned.list_favorites().unwrap()
    );
}

#[test]
fn corrupt_snapshot_payload_falls_back_to_the_verified_journal() {
    let drive = MockDrive::new(b"snapshot");
    let (_dir, a) = peer(&drive);
    let key = source(&track(&drive, "History"));
    a.set_favorite(&key, true, 1).unwrap();
    sync(&a, &drive);
    let corrupt = encode(&user_sync::Document {
        account: drive.account.clone(),
        version: user_sync::VERSION,
        contents: user_sync::Contents::Snapshot {
            sqlite: "invalid SQLite".into(),
        },
    })
    .unwrap();
    drive.create("corrupt-snapshot", &corrupt, false).unwrap();
    let (_dir, b) = peer(&drive);
    sync(&b, &drive);
    assert!(b.is_favorite(&key).unwrap());
    assert!(b
        .status()
        .unwrap()
        .error
        .unwrap()
        .contains("снимков SQLite"));
    assert!(!b.status().unwrap().repair_required);
}
