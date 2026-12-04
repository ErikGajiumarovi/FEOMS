use super::*;
use crate::{
    application::{
        listening::{ListeningHistory, ListeningStore},
        ports::Audio,
        store::{
            InMemoryUserDataStore, ItemMove, StoredPlaylistItem, UserDataStore, ARTWORK_CACHE_BYTES,
        },
        Command, Reply, Service,
    },
    domain::{
        AudioSettings, EqualizerSettings, Phase, Playback, RepeatMode, ReplayGainMode, ResumeState,
        Track,
    },
};
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
};

fn track(id: &str, title: &str) -> Track {
    Track {
        id: id.into(),
        title: title.into(),
        ..Track::default()
    }
}

fn create_v1(profile: &Path) -> Connection {
    let mut connection = Connection::open(profile.join(DATABASE_FILE)).unwrap();
    let tx = connection.transaction().unwrap();
    tx.execute_batch(INITIAL_SCHEMA).unwrap();
    let library = Library {
        drive: Some(DriveFolder {
            id: "original".into(),
            name: "Original".into(),
            downloaded: 1,
            reused: 0,
            removed: 0,
        }),
        tracks: vec![track("old", "Original")],
        ..Library::default()
    };
    write_library(&tx, &library, Some(Path::new("drive/cache"))).unwrap();
    tx.execute(
        "INSERT INTO listening_sessions
            (session_id, source_key, track_id, track_metadata, started_at, listened_ms)
         VALUES ('v1-session', 'drive:original', 'old', ?1, 100, 4000)",
        [serde_json::to_string(&library.tracks[0]).unwrap()],
    )
    .unwrap();
    tx.execute(
        "UPDATE active_tracks SET metadata = json_remove(metadata, '$.genre', '$.has_artwork', '$.has_lyrics')",
        [],
    ).unwrap();
    tx.execute(
        "UPDATE listening_sessions SET track_metadata = json_remove(
            track_metadata, '$.has_artwork', '$.has_lyrics')",
        [],
    )
    .unwrap();
    tx.pragma_update(None, "user_version", 1).unwrap();
    tx.commit().unwrap();
    connection
}

#[test]
fn version_one_upgrade_preserves_library_and_history_and_ignores_legacy_json() {
    let profile = tempfile::tempdir().unwrap();
    drop(create_v1(profile.path()));
    let legacy_path = profile.path().join("library.json");
    let legacy = serde_json::to_vec(&Library {
        tracks: vec![track("other", "Other collection")],
        ..Library::default()
    })
    .unwrap();
    fs::write(&legacy_path, &legacy).unwrap();
    let db = DeviceDatabase::open(profile.path()).unwrap();
    assert_eq!(db.profile_dir(), profile.path().canonicalize().unwrap());
    assert_eq!(db.database_path(), db.profile_dir().join(DATABASE_FILE));
    assert_eq!(fs::read(legacy_path).unwrap(), legacy);
    assert_eq!(db.load().unwrap().tracks, [track("old", "Original")]);
    let history = db.history(0, 10).unwrap();
    assert_eq!(history.total_ms, 4000);
    assert_eq!(history.entries[0].session_id, "v1-session");
    assert_eq!(db.load_audio_settings().unwrap(), AudioSettings::default());
    assert_eq!(
        db.lock()
            .unwrap()
            .pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
            .unwrap(),
        SCHEMA_VERSION
    );
}

#[test]
fn version_two_error_rolls_back_every_statement_and_can_retry() {
    let profile = tempfile::tempdir().unwrap();
    let connection = create_v1(profile.path());
    // The collision comes after several v2 tables have already been created.
    connection
        .execute("CREATE TABLE artwork_cache (collision INTEGER)", [])
        .unwrap();
    assert!(DeviceDatabase::open(profile.path())
        .err()
        .unwrap()
        .contains("artwork_cache"));
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 1);
    let leaked_tables: u32 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE name IN ('user_preferences', 'favorites',
            'playlists', 'playlist_items')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(leaked_tables, 0);
    connection.execute("DROP TABLE artwork_cache", []).unwrap();
    let db = DeviceDatabase::open(profile.path()).unwrap();
    assert_eq!(db.load().unwrap().tracks[0].title, "Original");
    assert_eq!(db.history(0, 1).unwrap().total_sessions, 1);
}

#[test]
fn future_schema_versions_are_rejected() {
    let profile = tempfile::tempdir().unwrap();
    let c = Connection::open(profile.path().join(DATABASE_FILE)).unwrap();
    c.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    let error = DeviceDatabase::open(profile.path()).err().unwrap();
    assert!(error.ends_with(&format!(": {}.", SCHEMA_VERSION + 1)));
}

#[test]
fn version_five_removes_saved_speed_and_keeps_other_audio_preferences() {
    let profile = tempfile::tempdir().unwrap();
    let db = DeviceDatabase::open(profile.path()).unwrap();
    {
        let conn = db.lock().unwrap();
        conn.pragma_update(None, "user_version", 4).unwrap();
        conn.execute(
            "INSERT INTO user_preferences VALUES ('audio', ?1)",
            [r#"{"speed":1.75,"volume":0.5,"muted":true,"repeat_mode":"all","shuffle":true}"#],
        )
        .unwrap();
    }
    drop(db);
    let upgraded = DeviceDatabase::open(profile.path()).unwrap();
    let stored: String = upgraded
        .lock()
        .unwrap()
        .query_row(
            "SELECT value FROM user_preferences WHERE key='audio'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(serde_json::from_str::<serde_json::Value>(&stored)
        .unwrap()
        .get("speed")
        .is_none());
    assert_eq!(
        upgraded.load_audio_settings().unwrap(),
        AudioSettings {
            volume: 0.5,
            muted: true,
            repeat_mode: RepeatMode::All,
            shuffle: true,
            ..AudioSettings::default()
        }
    );
}

#[test]
fn version_four_removes_local_tracks_and_bookmarks_from_device_and_its_import_copy() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path();
    let db = DeviceDatabase::open(path).unwrap();
    let folder = path.join("original-music");
    fs::create_dir(&folder).unwrap();
    let original = folder.join("local.flac");
    fs::write(&original, b"audio").unwrap();
    db.save(&Library {
        folder: Some(folder),
        tracks: vec![track("local.flac", "Local")],
        ..Library::default()
    })
    .unwrap();
    let legacy = path.join("personal-sync");
    fs::create_dir(&legacy).unwrap();
    let backup = legacy.join("local-before-import-fixture.sqlite3");
    {
        let db = db.lock().unwrap();
        db.pragma_update(None, "user_version", 3).unwrap();
        db.execute_batch(
            r#"CREATE TABLE bookmarks(label TEXT);
             INSERT INTO bookmarks VALUES ('retired');
             INSERT INTO favorites VALUES ('local:folder/local.flac',1), ('drive:cached',2);
             INSERT INTO playlists VALUES ('mix','Mixed',NULL,1,1);
             INSERT INTO playlist_items VALUES
                ('local','mix',0,'local:folder/local.flac','local.flac',1,'Local',NULL,NULL),
                ('drive','mix',1,'drive:cached','cached',1,'Cached',NULL,NULL);
             INSERT INTO user_preferences VALUES ('resume','{"source_key":"local:folder/local.flac"}');
             INSERT INTO artwork_cache VALUES ('old-hash','image/png',X'1234',1,1);"#,
        )
        .unwrap();
        for (id, source) in [
            ("local", "local:folder/local.flac"),
            ("drive", "drive:cached"),
        ] {
            db.execute(
                "INSERT INTO listening_sessions (session_id, source_key, track_id, track_metadata, started_at, listened_ms)
                 VALUES (?1, ?2, ?1, ?3, 100, 4000)",
                params![id, source, serde_json::to_string(&track(id, id)).unwrap()],
            )
            .unwrap();
        }
        db.backup("main", &backup, None).unwrap();
    }
    drop(db);

    let upgraded = DeviceDatabase::open(path).unwrap();
    let active = upgraded.load().unwrap();
    assert!(active.folder.is_none() && active.tracks.is_empty());
    assert_eq!(
        upgraded.history(0, 5).unwrap().entries[0].session_id,
        "drive"
    );
    assert_eq!(fs::read(original).unwrap(), b"audio");
    for db in [
        Connection::open(upgraded.database_path()).unwrap(),
        Connection::open(&backup).unwrap(),
    ] {
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        for table in ["listening_sessions", "favorites", "playlist_items"] {
            assert_eq!(
                query_rows(&db, &format!("SELECT source_key FROM {table}"), [], |row| {
                    row.get::<_, String>(0)
                })
                .unwrap(),
                ["drive:cached"]
            );
        }
        assert_eq!(
            db.query_row("SELECT position FROM playlist_items", [], |row| row
                .get::<_, u64>(0))
                .unwrap(),
            0
        );
        for query in [
            "SELECT name FROM sqlite_schema WHERE name='bookmarks'",
            "SELECT key FROM user_preferences WHERE key='resume'",
            "SELECT cache_key FROM artwork_cache",
        ] {
            assert!(query_rows(&db, query, [], |row| row.get::<_, String>(0))
                .unwrap()
                .is_empty());
        }
    }
}

#[test]
fn playlist_item_move_resolves_the_current_position_after_an_earlier_removal() {
    let profile = tempfile::tempdir().unwrap();
    let db = DeviceDatabase::open(profile.path()).unwrap();
    db.create_playlist("playlist", "Playlist", None, 1).unwrap();
    let [a, b, c, d] = ["a", "b", "c", "d"].map(playlist_item);
    db.add_playlist_items("playlist", &[a, b.clone(), c.clone(), d.clone()], 2)
        .unwrap();
    db.remove_playlist_item("playlist", "a", 3).unwrap();
    let movement = ItemMove {
        from: None,
        to: None,
        item_id: Some("c".into()),
        delta: Some(1),
    };
    let updated = db.reorder_playlist_item("playlist", movement, 4).unwrap();
    assert_eq!(updated.items, [b, d, c]);
}

#[test]
fn version_two_upgrade_adds_metadata_without_losing_preferences() {
    let profile = tempfile::tempdir().unwrap();
    let db = DeviceDatabase::open(profile.path()).unwrap();
    db.save_audio_settings(&saved_settings()).unwrap();
    let c = db.lock().unwrap();
    c.execute_batch("DROP TABLE app_meta; PRAGMA user_version = 2;")
        .unwrap();
    drop(c);
    drop(db);
    let db = DeviceDatabase::open(profile.path()).unwrap();
    assert_eq!(db.load_audio_settings().unwrap(), saved_settings());
    assert_eq!(db.get_meta("metadata_index_version").unwrap(), None);
    db.set_meta("metadata_index_version", "2").unwrap();
    assert_eq!(
        db.get_meta("metadata_index_version").unwrap().as_deref(),
        Some("2")
    );
}

#[test]
fn populated_v1_drive_metadata_is_enriched_once_offline_without_interrupting_playback() {
    struct CachedCollection {
        db: DeviceDatabase,
        scans: Arc<AtomicUsize>,
    }

    impl Collection for CachedCollection {
        fn load(&self) -> Result<Library, String> {
            self.db.load()
        }
        fn scan(&self, folder: &Path) -> Result<Library, String> {
            self.scans.fetch_add(1, Ordering::Relaxed);
            let old = self.load()?;
            assert_eq!(old.folder.as_deref(), Some(folder));
            let mut track = old.tracks[0].clone();
            track.genre = Some("Ambient".into());
            track.has_artwork = true;
            Ok(Library {
                folder: Some(folder.into()),
                tracks: vec![track],
                ..Library::default()
            })
        }
        fn save(&self, library: &Library) -> Result<(), String> {
            self.db.save(library)
        }
        fn resolve(&self, root: &Path, id: &str) -> Result<PathBuf, String> {
            self.db.resolve(root, id)
        }
    }

    #[derive(Default)]
    struct TestAudio(Playback);
    impl Audio for TestAudio {
        fn play(&mut self, id: &str, _: &Path) -> Result<(), String> {
            self.0 = Playback {
                track_id: Some(id.into()),
                position_secs: 4.0,
                phase: Phase::Playing,
                ..Playback::default()
            };
            Ok(())
        }
        fn pause(&mut self) -> Result<(), String> {
            self.0.phase = Phase::Paused;
            Ok(())
        }
        fn resume(&mut self) -> Result<(), String> {
            self.0.phase = Phase::Playing;
            Ok(())
        }
        fn stop(&mut self) -> Result<(), String> {
            self.0 = Playback::default();
            Ok(())
        }
        fn state(&mut self) -> Playback {
            self.0.clone()
        }
    }

    let profile = tempfile::tempdir().unwrap();
    let connection = create_v1(profile.path());
    let metadata = DriveFolder {
        id: "drive-id".into(),
        name: "Music".into(),
        downloaded: 1,
        reused: 0,
        removed: 0,
    };
    connection
        .execute(
            "UPDATE active_library SET folder = 'drive/snapshot', drive_metadata = ?1",
            [serde_json::to_string(&metadata).unwrap()],
        )
        .unwrap();
    drop(connection);
    let root = profile.path().join("drive/snapshot");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("old"), "cached audio").unwrap();
    let db = DeviceDatabase::open(profile.path()).unwrap();
    let old = db.load().unwrap();
    assert_eq!(old.drive.as_ref(), Some(&metadata));
    assert_eq!(old.tracks[0].genre, None);
    assert!(!old.tracks[0].has_artwork);
    assert_eq!(db.get_meta("metadata_index_version").unwrap(), None);
    let scans = Arc::new(AtomicUsize::new(0));
    let service = Service::with_stores(
        Box::new(CachedCollection {
            db: db.clone(),
            scans: Arc::clone(&scans),
        }),
        Box::<TestAudio>::default(),
        None,
        Arc::new(db.clone()),
        Arc::new(db.clone()),
    )
    .unwrap();
    service
        .execute(Command::Play {
            id: "old".into(),
            expected_source_key: None,
        })
        .unwrap();
    service.run_background_tick();
    let enriched = db.load().unwrap();
    assert_eq!(enriched.drive, old.drive);
    assert_eq!(enriched.folder, old.folder);
    assert_eq!(enriched.tracks[0].genre.as_deref(), Some("Ambient"));
    assert!(enriched.tracks[0].has_artwork);
    let Reply::Playback(state) = service.execute(Command::State).unwrap() else {
        panic!("expected playback");
    };
    assert_eq!(state.phase, Phase::Playing);
    assert_eq!(state.track_id.as_deref(), Some("old"));
    assert_eq!(state.position_secs, 4.0);
    assert_eq!(
        db.get_meta("metadata_index_version").unwrap().as_deref(),
        Some("2")
    );
    service.run_background_tick();
    assert_eq!(scans.load(Ordering::Relaxed), 1);
}

fn saved_settings() -> AudioSettings {
    AudioSettings {
        volume: 0.42,
        muted: true,
        repeat_mode: RepeatMode::All,
        shuffle: true,
        replay_gain: ReplayGainMode::Album,
        equalizer: EqualizerSettings {
            enabled: true,
            preset: "vocal".into(),
            bands: EqualizerSettings::preset_bands("vocal").unwrap(),
        },
    }
}

fn saved_resume() -> ResumeState {
    ResumeState {
        source_key: "source".into(),
        track_id: "track".into(),
        position_secs: 12.5,
        updated_at: 42,
    }
}

#[test]
fn preferences_and_resume_persist_and_validate_positions() {
    let profile = tempfile::tempdir().unwrap();
    let db = DeviceDatabase::open(profile.path()).unwrap();
    assert_eq!(db.load_audio_settings().unwrap(), AudioSettings::default());
    assert_eq!(db.load_resume_state().unwrap(), None);
    let settings = saved_settings();
    let resume = saved_resume();
    db.save_audio_settings(&settings).unwrap();
    db.save_resume_state(Some(&resume)).unwrap();
    drop(db);
    let db = DeviceDatabase::open(profile.path()).unwrap();
    assert_eq!(db.load_audio_settings().unwrap(), settings);
    assert_eq!(db.load_resume_state().unwrap(), Some(resume.clone()));
    assert!(db
        .save_resume_state(Some(&ResumeState {
            position_secs: f64::INFINITY,
            ..resume.clone()
        }))
        .is_err());
    assert_eq!(db.load_resume_state().unwrap(), Some(resume));
    db.save_resume_state(None).unwrap();
    assert_eq!(db.load_resume_state().unwrap(), None);
    db.save_audio_settings(&AudioSettings {
        volume: f64::NAN,
        ..settings
    })
    .unwrap();
    assert_eq!(db.load_audio_settings().unwrap().volume, 1.0);
}

fn verify_favorites(store: &dyn UserDataStore) {
    assert!(store.list_favorites().unwrap().is_empty());
    assert!(store.set_favorite("local:a", true, 11).unwrap());
    assert!(store.set_favorite("drive:a", true, 12).unwrap());
    assert!(store.set_favorite("local:a", true, 99).unwrap());
    assert_eq!(
        store.list_favorites().unwrap(),
        [("drive:a".into(), 12), ("local:a".into(), 11)]
    );
    assert!(store.is_favorite("local:a").unwrap());
    assert!(!store.set_favorite("local:a", false, 13).unwrap());
    assert!(!store.is_favorite("local:a").unwrap());
    assert!(store.is_favorite("drive:a").unwrap());
}

fn playlist_item(id: &str) -> StoredPlaylistItem {
    StoredPlaylistItem {
        item_id: id.into(),
        source_key: "drive:shared".into(),
        track_id: "shared".into(),
        added_at: 20,
        fallback_title: format!("Title {id}"),
        fallback_artist: Some("Artist".into()),
        fallback_album: Some("Album".into()),
    }
}

fn verify_playlists(store: &dyn UserDataStore) {
    assert_eq!(store.get_playlist("missing").unwrap(), None);
    assert!(store
        .add_playlist_items("missing", &[playlist_item("a")], 12)
        .is_err());
    let p = store
        .create_playlist("p", "First", Some("description"), 10)
        .unwrap();
    assert_eq!((p.created_at, p.updated_at), (10, 10));
    assert!(store.create_playlist("p", "Duplicate", None, 20).is_err());
    store.create_playlist("q", "Second", None, 11).unwrap();
    assert_eq!(store.list_playlists().unwrap()[0].id, "q");
    let p = store.update_playlist("p", "New name", None, 12).unwrap();
    assert_eq!(p.name, "New name");
    assert_eq!(p.description, None);
    let a = playlist_item("a");
    let b = playlist_item("b");
    let c = playlist_item("c");
    let p = store
        .add_playlist_items("p", &[a.clone(), b.clone(), c.clone()], 13)
        .unwrap();
    assert_eq!(p.items, [a.clone(), b.clone(), c.clone()]);
    let summary = &store.list_playlists().unwrap()[0];
    assert_eq!(
        (summary.id.as_str(), summary.track_count, summary.updated_at),
        ("p", 3, 13)
    );
    assert!(store
        .add_playlist_items("q", &[playlist_item("valid"), a.clone()], 99)
        .is_err());
    assert_eq!(store.get_playlist("q").unwrap().unwrap().items, []);
    assert_eq!(store.get_playlist("q").unwrap().unwrap().updated_at, 11);
    let index_move = |from, to| ItemMove {
        from: Some(from),
        to: Some(to),
        item_id: None,
        delta: None,
    };
    assert!(store
        .reorder_playlist_item("p", index_move(3, 0), 99)
        .is_err());
    assert!(store.remove_playlist_item("p", "unknown", 99).is_err());
    assert_eq!(store.get_playlist("p").unwrap(), Some(p));
    let p = store
        .reorder_playlist_item("p", index_move(0, 2), 14)
        .unwrap();
    assert_eq!(p.items, [b.clone(), c.clone(), a.clone()]);
    let p = store
        .reorder_playlist_item("p", index_move(2, 0), 15)
        .unwrap();
    assert_eq!(p.items, [a.clone(), b.clone(), c.clone()]);
    let p = store
        .reorder_playlist_item("p", index_move(1, 1), 16)
        .unwrap();
    assert_eq!(p.items, [a.clone(), b.clone(), c.clone()]);
    let p = store.remove_playlist_item("p", "b", 17).unwrap();
    assert_eq!(p.items, [a.clone(), c.clone()]);
    let p = store
        .add_playlist_items("p", std::slice::from_ref(&b), 18)
        .unwrap();
    assert_eq!(p.items, [a.clone(), c, b]);
    assert!(store.delete_playlist("p").unwrap());
    assert!(!store.delete_playlist("p").unwrap());
    assert_eq!(store.get_playlist("p").unwrap(), None);
    assert_eq!(
        store
            .add_playlist_items("q", std::slice::from_ref(&a), 19)
            .unwrap()
            .items,
        [a]
    );
}

fn verify_artwork_cache(store: &dyn UserDataStore) {
    let item = vec![0xA5; ARTWORK_CACHE_BYTES / 2];
    store
        .put_cached_artwork("a", "image/png", &item, 10)
        .unwrap();
    store
        .put_cached_artwork("b", "image/jpeg", &item, 10)
        .unwrap();
    let (mime, bytes) = store.get_cached_artwork("a", 10).unwrap().unwrap();
    assert_eq!(mime, "image/png");
    assert_eq!(bytes, item);
    store
        .put_cached_artwork("c", "image/webp", b"art", 10)
        .unwrap();
    assert_eq!(store.get_cached_artwork("b", 11).unwrap(), None);
    store
        .put_cached_artwork("a", "image/webp", b"new", 12)
        .unwrap();
    assert_eq!(
        store.get_cached_artwork("a", 13).unwrap(),
        Some(("image/webp".into(), b"new".to_vec()))
    );
    assert_eq!(
        store.get_cached_artwork("c", 13).unwrap(),
        Some(("image/webp".into(), b"art".to_vec()))
    );
    let oversize = vec![0; ARTWORK_CACHE_BYTES + 1];
    store
        .put_cached_artwork("a", "image/png", &oversize, 14)
        .unwrap();
    assert_eq!(
        store.get_cached_artwork("a", 15).unwrap(),
        Some(("image/webp".into(), b"new".to_vec()))
    );
}

#[test]
fn sqlite_user_data_contract_and_lru() {
    let profile = tempfile::tempdir().unwrap();
    let db = DeviceDatabase::open(profile.path()).unwrap();
    verify_favorites(&db);
    verify_playlists(&db);
    verify_artwork_cache(&db);
    drop(db);
    let db = DeviceDatabase::open(profile.path()).unwrap();
    assert!(db.is_favorite("drive:a").unwrap());
    assert_eq!(
        db.get_playlist("q").unwrap().unwrap().items,
        [playlist_item("a")]
    );
    assert_eq!(
        db.get_cached_artwork("a", 16).unwrap(),
        Some(("image/webp".into(), b"new".to_vec()))
    );
}

#[test]
fn in_memory_user_data_matches_sqlite_contract() {
    let store = InMemoryUserDataStore::default();
    verify_favorites(&store);
    verify_playlists(&store);
    verify_artwork_cache(&store);
    assert_eq!(
        store.load_audio_settings().unwrap(),
        AudioSettings::default()
    );
    store.save_audio_settings(&saved_settings()).unwrap();
    assert_eq!(store.load_audio_settings().unwrap(), saved_settings());
    store.save_resume_state(Some(&saved_resume())).unwrap();
    assert_eq!(store.load_resume_state().unwrap(), Some(saved_resume()));
    store.save_resume_state(None).unwrap();
    assert_eq!(store.load_resume_state().unwrap(), None);
}

#[test]
fn filtered_history_shares_library_search_and_filters_before_pagination() {
    let profile = tempfile::tempdir().unwrap();
    let db = DeviceDatabase::open(profile.path()).unwrap();
    let song = Track {
        artist: Some("Studio Session".into()),
        album: Some("Ёлки Café".into()),
        ..track("track", "Blue Hour")
    };
    db.checkpoint("early", "local:track", &song, 100, 400)
        .unwrap();
    db.checkpoint("late", "local:track", &song, 120, 600)
        .unwrap();
    db.checkpoint("other", "local:other", &track("other", "Blue"), 130, 999)
        .unwrap();
    let query = Some("Studio blue ЕЛКИ Cafe\u{301}");
    for (offset, id) in [(0, "late"), (1, "early")] {
        let history = db.history_filtered(offset, 1, query).unwrap();
        assert_eq!((history.total_sessions, history.total_ms), (2, 1000));
        assert_eq!(history.entries[0].session_id, id);
    }
    assert!(db.history_filtered(2, 1, query).unwrap().entries.is_empty());
    assert_eq!(
        db.history_filtered(0, 5, Some("mismatch")).unwrap(),
        ListeningHistory::default()
    );
    assert_eq!(
        db.history_filtered(0, 5, Some("   ")).unwrap(),
        db.history(0, 5).unwrap()
    );
}

#[test]
fn stats_count_source_keys_use_utc_days_and_track_a_streak() {
    let profile = tempfile::tempdir().unwrap();
    let db = DeviceDatabase::open(profile.path()).unwrap();
    let a = Track {
        artist: Some("Lead".into()),
        album_artist: Some("Band".into()),
        album: Some("Sessions".into()),
        ..track("same", "Original title")
    };
    let renamed = Track {
        title: "New title".into(),
        ..a.clone()
    };
    let b = Track {
        artist: Some("Guest".into()),
        album_artist: Some("Band".into()),
        album: Some("Sessions".into()),
        ..track("same", "Different source")
    };
    let c = Track {
        album: Some("Unknown artist".into()),
        ..track("c", "Older")
    };
    let day = 86_400;
    db.checkpoint("old", "local:c", &c, 15 * day, 9000).unwrap();
    db.checkpoint("a1", "drive:a", &a, 17 * day, 100).unwrap();
    db.checkpoint("a2", "drive:a", &renamed, 18 * day - 1, 1100)
        .unwrap();
    db.checkpoint("b1", "local:b", &b, 18 * day, 800).unwrap();

    let stats = db.stats_at(Some(3), 1, 19, true).unwrap();
    assert_eq!(stats.period_days, Some(3));
    assert_eq!(
        (
            stats.total_ms,
            stats.total_sessions,
            stats.unique_tracks,
            stats.streak_days
        ),
        (2000, 3, 2, 2)
    );
    assert_eq!(stats.top_tracks.len(), 1);
    assert_eq!(stats.top_tracks[0].source_key, "drive:a");
    assert_eq!(stats.top_tracks[0].title, "New title");
    assert_eq!(stats.top_tracks[0].play_count, 2);
    assert_eq!(stats.top_tracks[0].total_ms, 1200);
    assert_eq!(stats.top_artists[0].artist, "Lead");
    assert_eq!(stats.top_albums[0].artist.as_deref(), Some("Band"));
    assert_eq!(stats.top_albums[0].play_count, 3);
    let metrics = stats.track_metrics.as_ref().unwrap();
    assert_eq!(metrics.len(), 2);
    assert_eq!(metrics["drive:a"].play_count, 2);
    assert_eq!(metrics["drive:a"].last_played_at, 18 * day - 1);
    assert_eq!(metrics["local:b"].total_ms, 800);
    assert!(!metrics.contains_key("local:c"));
    let daily: Vec<_> = stats
        .daily_activity
        .iter()
        .map(|row| (row.date.as_str(), row.sessions, row.total_ms))
        .collect();
    assert_eq!(daily, [("1970-01-18", 2, 1200), ("1970-01-19", 1, 800)]);
    assert_eq!(db.stats_at(Some(1), 1, 19, false).unwrap().streak_days, 2);
    assert_eq!(db.stats_at(None, 1, 18, false).unwrap().streak_days, 2);
    assert_eq!(db.stats_at(None, 1, 20, false).unwrap().streak_days, 0);
    assert_eq!(db.stats(None, 20, false).unwrap().total_sessions, 4);
    assert_eq!(
        db.stats_at(Some(0), 20, 19, false).unwrap().total_sessions,
        0
    );
    assert!(db
        .stats_at(None, 0, 19, false)
        .unwrap()
        .top_tracks
        .is_empty());
    assert_eq!(
        db.track_play_counts().unwrap()["drive:a"],
        (2, 1200, 18 * day - 1)
    );

    assert!(db.delete_session("a2").unwrap());
    assert!(!db.delete_session("a2").unwrap());
    assert_eq!(
        db.track_play_counts().unwrap()["drive:a"],
        (1, 100, 17 * day)
    );
    for entry in db.history(0, 10).unwrap().entries {
        assert!(db.delete_session(&entry.session_id).unwrap());
    }
    assert!(db.track_play_counts().unwrap().is_empty());
    assert_eq!(db.history(0, 1).unwrap(), ListeningHistory::default());
    assert_eq!(
        db.stats_at(None, 10, 19, false).unwrap(),
        Default::default()
    );
}
