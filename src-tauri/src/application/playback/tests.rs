use super::*;
use crate::application::{
    listening::{ListenEntry, ListeningHistory},
    ports::{Audio, Collection},
    store::UserDataStore,
};
use crate::domain::{DriveFolder, QueueInsertPosition};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
};

#[derive(Default)]
struct Backend {
    state: Playback,
    end_on_state: Option<f64>,
    end_on_take_finished: Option<f64>,
    finished: Option<(String, f64)>,
    short_track: Option<String>,
    instant_end: bool,
    failed_track: Option<String>,
    end_on_seek: Option<f64>,
    reject_seek: bool,
    attempts: Vec<String>,
    volume: f64,
    muted: bool,
    speed: f64,
    dsp: Vec<(f64, EqualizerSettings)>,
    reject_dsp: bool,
    reject_volume: bool,
    reject_volume_restore: bool,
}

struct TestAudio(Arc<Mutex<Backend>>);

impl Audio for TestAudio {
    fn play(&mut self, id: &str, _: &Path) -> Result<(), String> {
        let mut backend = self.0.lock().unwrap();
        backend.attempts.push(id.into());
        backend.finished = None;
        backend.end_on_state = if backend.instant_end {
            Some(0.0)
        } else {
            (backend.short_track.as_deref() == Some(id)).then_some(0.125)
        };
        backend.state = Playback {
            track_id: Some(id.into()),
            phase: Phase::Playing,
            ..Playback::default()
        };
        if backend.failed_track.as_deref() == Some(id) {
            backend.state.phase = Phase::Error;
            backend.state.error = Some("cannot decode".into());
            return Err("cannot decode".into());
        }
        Ok(())
    }

    fn pause(&mut self) -> Result<(), String> {
        let mut backend = self.0.lock().unwrap();
        if backend.state.phase == Phase::Playing {
            backend.state.phase = Phase::Paused;
        }
        Ok(())
    }

    fn resume(&mut self) -> Result<(), String> {
        let mut backend = self.0.lock().unwrap();
        if backend.state.phase == Phase::Paused {
            backend.state.phase = Phase::Playing;
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
        let mut backend = self.0.lock().unwrap();
        backend.end_on_state = None;
        backend.finished = None;
        backend.state = Playback::default();
        Ok(())
    }

    fn seek(&mut self, seconds: f64) -> Result<(), String> {
        let mut backend = self.0.lock().unwrap();
        if backend.reject_seek {
            return Err("seek rejected".into());
        }
        backend.state.position_secs = seconds;
        backend.end_on_state = backend.end_on_seek.take();
        Ok(())
    }

    fn set_volume(&mut self, volume: f64) -> Result<(), String> {
        let mut backend = self.0.lock().unwrap();
        if backend.reject_volume || (backend.reject_volume_restore && volume == 1.0) {
            return Err("volume rejected".into());
        }
        backend.volume = volume;
        Ok(())
    }

    fn set_muted(&mut self, muted: bool) -> Result<(), String> {
        self.0.lock().unwrap().muted = muted;
        Ok(())
    }

    fn set_speed(&mut self, speed: f64) -> Result<(), String> {
        self.0.lock().unwrap().speed = speed;
        Ok(())
    }

    fn set_audio_dsp(&mut self, gain: f64, eq: &EqualizerSettings) -> Result<(), String> {
        let mut backend = self.0.lock().unwrap();
        if backend.reject_dsp {
            return Err("DSP rejected".into());
        }
        backend.dsp.push((gain, eq.clone()));
        Ok(())
    }

    fn state(&mut self) -> Playback {
        let mut backend = self.0.lock().unwrap();
        if let Some(position) = backend.end_on_state.take() {
            backend.finished = backend.state.track_id.take().map(|id| (id, position));
            backend.state = Playback::default();
        }
        backend.state.clone()
    }

    fn take_finished(&mut self) -> Option<(String, f64)> {
        let mut backend = self.0.lock().unwrap();
        if let Some(position) = backend.end_on_take_finished.take() {
            backend.finished = backend.state.track_id.take().map(|id| (id, position));
            backend.state = Playback::default();
        }
        backend.finished.take()
    }
}

struct TestCollection(Library);

impl Collection for TestCollection {
    fn load(&self) -> Result<Library, String> {
        Ok(self.0.clone())
    }

    fn scan(&self, folder: &Path) -> Result<Library, String> {
        Ok(Library {
            folder: Some(folder.to_path_buf()),
            ..self.0.clone()
        })
    }

    fn save(&self, _: &Library) -> Result<(), String> {
        Ok(())
    }

    fn resolve(&self, folder: &Path, id: &str) -> Result<PathBuf, String> {
        Ok(folder.join(id))
    }
}

#[derive(Default)]
struct TestHistory {
    checkpoints: Mutex<Vec<ListenEntry>>,
    failures: Mutex<usize>,
    write_attempts: AtomicUsize,
    queries: Mutex<Vec<(u32, u32)>>,
}

impl ListeningStore for TestHistory {
    fn checkpoint(
        &self,
        session_id: &str,
        source_key: &str,
        track: &Track,
        started_at: u64,
        listened_ms: u64,
    ) -> Result<(), String> {
        self.write_attempts.fetch_add(1, Ordering::Relaxed);
        {
            let mut failures = self.failures.lock().unwrap();
            if *failures > 0 {
                *failures -= 1;
                return Err("database busy".into());
            }
        }
        self.checkpoints.lock().unwrap().push(ListenEntry {
            session_id: session_id.into(),
            source_key: source_key.into(),
            available_track_id: None,
            track: track.clone(),
            started_at,
            listened_ms,
        });
        Ok(())
    }

    fn history(&self, offset: u32, limit: u32) -> Result<ListeningHistory, String> {
        self.queries.lock().unwrap().push((offset, limit));
        Ok(ListeningHistory::default())
    }

    fn delete_session(&self, session_id: &str) -> Result<bool, String> {
        let mut entries = self.checkpoints.lock().unwrap();
        let before = entries.len();
        entries.retain(|entry| entry.session_id != session_id);
        Ok(entries.len() < before)
    }

    fn clear_history(&self) -> Result<u64, String> {
        let mut entries = self.checkpoints.lock().unwrap();
        let count = entries
            .iter()
            .map(|entry| &entry.session_id)
            .collect::<HashSet<_>>()
            .len();
        entries.clear();
        Ok(count as u64)
    }
}

fn track(id: &str) -> Track {
    Track {
        id: id.into(),
        title: id.into(),
        artist: None,
        album: None,
        codec: "FLAC".into(),
        sample_rate_hz: Some(96_000),
        bitrate_bps: None,
        bitrate_estimated: false,
        bit_depth: Some(24),
        channels: Some(2),
        duration_secs: Some(20.0),
        ..Track::default()
    }
}

struct Player {
    service: Arc<Service>,
    audio: Arc<Mutex<Backend>>,
    history: Arc<TestHistory>,
}

impl Player {
    fn new(ids: &[&str]) -> Self {
        let audio = Arc::new(Mutex::new(Backend::default()));
        let history = Arc::new(TestHistory::default());
        let service = Service::with_history(
            Box::new(TestCollection(Library {
                folder: Some("first".into()),
                tracks: ids.iter().map(|id| track(id)).collect(),
                ..Library::default()
            })),
            Box::new(TestAudio(audio.clone())),
            None,
            history.clone(),
        )
        .unwrap();
        Self {
            service: Arc::new(service),
            audio,
            history,
        }
    }

    fn command(&self, command: Command) -> Playback {
        let Reply::Playback(playback) = self.service.execute(command).unwrap() else {
            panic!("expected playback state")
        };
        playback
    }

    fn play(&self, id: &str) -> Playback {
        self.command(Command::Play {
            id: id.into(),
            expected_source_key: None,
        })
    }

    fn position(&self, position: f64) {
        self.audio.lock().unwrap().state.position_secs = position;
    }

    fn finish(&self, position: f64) {
        self.audio.lock().unwrap().end_on_state = Some(position);
    }

    fn checkpoints(&self) -> Vec<ListenEntry> {
        self.history.checkpoints.lock().unwrap().clone()
    }

    fn queue(&self, command: Command) -> QueueState {
        let Reply::Queue(queue) = self.service.execute(command).unwrap() else {
            panic!("expected queue state")
        };
        queue
    }

    fn add_next(&self, ids: &[&str], position: QueueInsertPosition) -> QueueState {
        self.queue(Command::QueueAdd {
            track_ids: ids.iter().map(|id| (*id).into()).collect(),
            position,
        })
    }

    fn active_session_id(&self) -> String {
        lock(&self.service.session)
            .unwrap()
            .transport
            .listening
            .as_ref()
            .unwrap()
            .id
            .to_string()
    }

    fn last_checkpoint(&self) -> Instant {
        lock(&self.service.session)
            .unwrap()
            .transport
            .last_checkpoint
            .unwrap()
    }
}

#[test]
fn pause_resume_and_seeks_count_only_played_progress_and_replay_starts_a_session() {
    let player = Player::new(&["one"]);
    assert_eq!(player.play("one").phase, Phase::Playing);
    player.position(0.5);
    assert_eq!(player.command(Command::Pause).phase, Phase::Paused);
    player.position(0.75);
    player.command(Command::State);
    player.command(Command::Pause);
    assert_eq!(player.checkpoints().len(), 1);
    assert_eq!(player.command(Command::Resume).phase, Phase::Playing);
    player.position(1.25);
    assert_eq!(
        player
            .command(Command::Seek {
                position_secs: 15.0
            })
            .position_secs,
        15.0
    );
    player.position(15.5);
    player.command(Command::Seek { position_secs: 5.0 });
    player.position(5.5);
    assert_eq!(player.command(Command::Stop).phase, Phase::Stopped);
    player.position(9.0);
    player.command(Command::State);
    player.play("one");
    player.position(0.25);
    player.command(Command::Stop);
    let checkpoints = player.checkpoints();
    let times: Vec<_> = checkpoints.iter().map(|entry| entry.listened_ms).collect();
    assert_eq!(times, [500, 1000, 1500, 2000, 250]);
    assert!(checkpoints[..4]
        .iter()
        .all(|entry| entry.session_id == checkpoints[0].session_id));
    assert_ne!(checkpoints[4].session_id, checkpoints[0].session_id);
    assert_eq!(checkpoints[4].source_key, checkpoints[0].source_key);
}

#[test]
fn periodic_checkpoints_retry_failed_ended_session_without_rewriting_successes() {
    let player = Player::new(&["one", "two"]);
    player.play("one");
    player.position(0.5);
    let due = player.last_checkpoint() + CHECKPOINT_INTERVAL;
    player
        .service
        .observe_playback(due - Duration::from_millis(1));
    assert!(player.checkpoints().is_empty());
    player.service.observe_playback(due);
    assert_eq!(player.checkpoints()[0].listened_ms, 500);
    player.service.observe_playback(due + CHECKPOINT_INTERVAL);
    assert_eq!(player.history.write_attempts.load(Ordering::Relaxed), 1);

    *player.history.failures.lock().unwrap() = 2;
    player.position(1.0);
    player
        .service
        .observe_playback(due + CHECKPOINT_INTERVAL * 2);
    player.position(1.5);
    player.command(Command::Next);
    assert_eq!(player.checkpoints().len(), 1);
    assert_eq!(
        player.audio.lock().unwrap().state.track_id.as_deref(),
        Some("two")
    );

    player
        .service
        .observe_playback(player.last_checkpoint() + CHECKPOINT_INTERVAL);
    let checkpoints = player.checkpoints();
    assert_eq!(checkpoints[1].track.id, "one");
    assert_eq!(checkpoints[1].session_id, checkpoints[0].session_id);
    assert_eq!(checkpoints[1].listened_ms, 1500);
    player
        .service
        .observe_playback(player.last_checkpoint() + CHECKPOINT_INTERVAL);
    assert_eq!(player.history.write_attempts.load(Ordering::Relaxed), 4);
}

#[test]
fn next_previous_and_natural_end_follow_library_order_without_wrapping() {
    let player = Player::new(&["one", "two", "three"]);
    player.play("one");
    assert_eq!(
        player.command(Command::Previous).track_id.as_deref(),
        Some("one")
    );
    assert_eq!(
        player.command(Command::Next).track_id.as_deref(),
        Some("two")
    );
    assert_eq!(
        player.command(Command::Previous).track_id.as_deref(),
        Some("one")
    );

    player.audio.lock().unwrap().short_track = Some("two".into());
    player.finish(2.0);
    player.service.observe_playback(Instant::now());
    assert_eq!(
        player.command(Command::State).track_id.as_deref(),
        Some("three")
    );
    player.audio.lock().unwrap().end_on_take_finished = Some(0.5);
    assert_eq!(player.command(Command::State).phase, Phase::Stopped);

    let checkpoints = player.checkpoints();
    assert_eq!(
        checkpoints
            .iter()
            .map(|entry| entry.listened_ms)
            .collect::<Vec<_>>(),
        [2000, 125, 500]
    );
    let backend = player.audio.lock().unwrap();
    assert_eq!(backend.attempts, ["one", "two", "one", "two", "three"]);
}

#[test]
fn manual_stop_cancels_a_pending_end_and_next_at_last_stops() {
    let player = Player::new(&["one", "two"]);
    player.play("one");
    player.finish(1.5);
    player.command(Command::Stop);
    player.service.observe_playback(Instant::now());
    assert_eq!(player.audio.lock().unwrap().attempts, ["one"]);
    assert_eq!(player.checkpoints()[0].listened_ms, 1500);
    player.play("two");
    assert_eq!(player.command(Command::Next).phase, Phase::Stopped);
    assert_eq!(player.audio.lock().unwrap().attempts, ["one", "two"]);
}

#[test]
fn seeking_the_displayed_duration_stays_inside_the_audio() {
    let player = Player::new(&["one"]);
    player.play("one");
    for expected in [Phase::Playing, Phase::Paused] {
        if expected == Phase::Paused {
            player.command(Command::Pause);
        }
        let state = player.command(Command::Seek {
            position_secs: 20.0,
        });
        assert_eq!(state.phase, expected);
        assert!((19.99..20.0).contains(&state.position_secs));
    }
}

#[test]
fn fractional_seek_endpoint_survives_a_json_round_trip() {
    let indexed = 20.137_437_640_999_998_f64;
    let player = Player::new(&["one"]);
    {
        let mut session = lock(&player.service.session).unwrap();
        Arc::make_mut(&mut session.library).tracks[0].duration_secs = Some(indexed);
    }
    player.play("one");
    player.command(Command::Pause);
    let wire = serde_json::json!({"op": "seek", "position_secs": indexed}).to_string();
    let command: Command = serde_json::from_str(&wire).unwrap();
    let state = player.command(command);
    assert_eq!(state.phase, Phase::Paused);
    assert_eq!(state.position_secs, indexed - 0.001);

    let earlier = indexed - 0.0005;
    let state = player.command(Command::Seek {
        position_secs: earlier,
    });
    assert_eq!(state.position_secs, earlier);
}

#[test]
fn seek_to_immediate_end_does_not_count_the_skipped_tail() {
    let player = Player::new(&["one", "two"]);
    player.play("one");
    player.position(1.0);
    player.audio.lock().unwrap().end_on_seek = Some(20.0);
    let playback = player.command(Command::Seek {
        position_secs: 20.0,
    });
    assert_eq!(playback.track_id.as_deref(), Some("two"));
    assert_eq!(player.checkpoints()[0].listened_ms, 1000);
}

#[test]
fn automatic_advance_reports_a_decode_error_without_skipping_to_the_next_track() {
    let player = Player::new(&["one", "two", "three"]);
    player.audio.lock().unwrap().failed_track = Some("two".into());
    player.play("one");
    player.finish(1.0);
    player.service.observe_playback(Instant::now());
    let playback = player.command(Command::State);
    assert_eq!(playback.phase, Phase::Error);
    assert_eq!(playback.track_id.as_deref(), Some("two"));
    assert_eq!(playback.error.as_deref(), Some("cannot decode"));
    assert_eq!(player.audio.lock().unwrap().attempts, ["one", "two"]);
    assert_eq!(
        player.command(Command::Next).track_id.as_deref(),
        Some("three")
    );
}

#[test]
fn play_rejects_a_source_key_from_a_different_folder_with_the_same_track_id() {
    let player = Player::new(&["01.flac", "02.flac"]);
    let queue = player.add_next(&["01.flac"], QueueInsertPosition::End);
    let source_a = queue.up_next[0].source_key.clone();
    player
        .service
        .execute(Command::SetFolder {
            path: "second".into(),
        })
        .unwrap();
    let playing = player.play("02.flac");
    assert_eq!(
        player
            .service
            .execute(Command::Play {
                id: "01.flac".into(),
                expected_source_key: Some(source_a),
            })
            .err()
            .as_deref(),
        Some("Трек относится к другой медиатеке.")
    );
    assert_eq!(player.command(Command::State), playing);
    assert_eq!(player.audio.lock().unwrap().attempts, ["02.flac"]);

    let queue = player.add_next(&["01.flac"], QueueInsertPosition::End);
    let playing = player.command(Command::Play {
        id: "01.flac".into(),
        expected_source_key: Some(queue.up_next[0].source_key.clone()),
    });
    assert_eq!(playing.track_id.as_deref(), Some("01.flac"));
}

#[test]
fn source_change_cancels_the_old_queue_and_keeps_same_named_tracks_distinct() {
    let player = Player::new(&["one", "two"]);
    player.play("one");
    player.finish(1.0);
    player
        .service
        .execute(Command::SetFolder {
            path: "second".into(),
        })
        .unwrap();
    assert_eq!(player.command(Command::State).phase, Phase::Stopped);
    assert_eq!(player.audio.lock().unwrap().attempts, ["one"]);
    player.play("one");
    player.position(0.5);
    player.command(Command::Stop);
    let checkpoints = player.checkpoints();
    assert_eq!(checkpoints.len(), 2);
    assert_eq!(checkpoints[0].track, checkpoints[1].track);
    assert_ne!(checkpoints[0].source_key, checkpoints[1].source_key);
    assert_eq!(checkpoints[0].listened_ms, 1000);
    assert_eq!(checkpoints[1].listened_ms, 500);
}

#[test]
fn drive_source_key_survives_cache_replacement_and_distinguishes_file_ids() {
    let library = Library {
        drive: Some(DriveFolder {
            downloaded: 0,
            reused: 0,
            removed: 0,
            id: "folder".into(),
            name: "FEOMS".into(),
        }),
        ..Library::default()
    };
    let key = |root, id| source_key(&library, Path::new(root), &track(id));
    assert_eq!(
        key("old-cache", "tracks/account/a"),
        key("new-cache", "tracks/account/a")
    );
    assert_ne!(
        key("new-cache", "tracks/account/a"),
        key("new-cache", "tracks/account/b")
    );
    assert_ne!(
        key("new-cache", "tracks/account/a"),
        key("new-cache", "tracks/other/a")
    );
    let mut moved = library.clone();
    moved.drive.as_mut().unwrap().id = "other-folder".into();
    assert_eq!(
        key("old-cache", "tracks/account/a"),
        source_key(&moved, Path::new("new-cache"), &track("tracks\\account\\a"))
    );
}

#[test]
fn system_media_snapshot_follows_transport_changes() {
    let player = Player::new(&["one", "two"]);
    let snapshot = || player.service.observe_playback(Instant::now()).unwrap();
    player.play("one");
    let initial = snapshot();
    assert_eq!(initial.playback.phase, Phase::Playing);
    player.command(Command::Pause);
    player.command(Command::Resume);
    let resumed = snapshot();
    assert_eq!(resumed.playback.phase, Phase::Playing);
    assert_ne!(resumed.timeline_revision, initial.timeline_revision);
    assert_eq!(player.command(Command::TogglePlayback).phase, Phase::Paused);
    player.command(Command::Seek { position_secs: 0.5 });
    let seek = snapshot();
    assert_eq!(seek.playback.phase, Phase::Paused);
    assert_eq!(seek.playback.position_secs, 0.5);
    assert_ne!(seek.timeline_revision, initial.timeline_revision);
    assert_eq!(
        player.command(Command::TogglePlayback).phase,
        Phase::Playing
    );
    player.finish(2.0);
    let next = snapshot();
    assert_eq!(next.playback.track_id.as_deref(), Some("two"));
    assert_ne!(seek.timeline_revision, next.timeline_revision);
    player.finish(2.0);
    assert_eq!(snapshot().playback.phase, Phase::Stopped);
    player.play("one");
    player.command(Command::Stop);
    assert!(snapshot().playback.track_id.is_none());
}

#[test]
fn monitor_shutdown_samples_and_flushes_before_joining() {
    let player = Player::new(&["one"]);
    player.play("one");
    player.position(1.5);
    *player.history.failures.lock().unwrap() = 1;
    let mut monitor = player.service.start_playback_monitor(|_| |_| {}).unwrap();
    monitor.shutdown();
    assert_eq!(player.checkpoints()[0].listened_ms, 1500);
    assert_eq!(player.history.write_attempts.load(Ordering::Relaxed), 2);
    assert_eq!(player.command(Command::State).phase, Phase::Stopped);
}

#[test]
fn history_command_uses_shared_json_defaults_and_bounds() {
    let player = Player::new(&[]);
    for request in [
        r#"{"op":"listening_history"}"#,
        r#"{"op":"listening_history","offset":7,"limit":0}"#,
        r#"{"op":"listening_history","limit":600}"#,
    ] {
        let response = player
            .service
            .execute(serde_json::from_str(request).unwrap())
            .unwrap();
        assert_eq!(
            serde_json::to_value(response).unwrap(),
            serde_json::json!({"total_ms":0, "total_sessions":0, "entries":[]})
        );
    }
    assert_eq!(
        *player.history.queries.lock().unwrap(),
        [(0, 50), (7, 1), (0, 200)]
    );
}

#[test]
fn metadata_enrichment_preserves_playback_but_stream_changes_stop_it() {
    let player = Player::new(&["track"]);
    player.play("track");
    player.position(3.25);
    let enriched = Track {
        genre: Some("Jazz".into()),
        year: Some(2026),
        has_artwork: true,
        ..track("track")
    };
    player
        .service
        .publish(Library {
            folder: Some("first".into()),
            tracks: vec![enriched.clone()],
            ..Library::default()
        })
        .unwrap();
    let state = player.command(Command::State);
    assert_eq!(state.track_id.as_deref(), Some("track"));
    assert_eq!(state.position_secs, 3.25);
    assert_eq!(state.phase, Phase::Playing);
    assert_eq!(player.audio.lock().unwrap().attempts, ["track"]);

    player
        .service
        .publish(Library {
            folder: Some("first".into()),
            tracks: vec![Track {
                channels: Some(1),
                ..enriched
            }],
            ..Library::default()
        })
        .unwrap();
    assert_eq!(player.command(Command::State).phase, Phase::Stopped);
}

#[test]
fn volume_and_mute_persist_across_restart_and_do_not_interrupt_playback() {
    let profile = tempfile::tempdir().unwrap();
    let create = || {
        let db = Arc::new(crate::DeviceDatabase::open(profile.path()).unwrap());
        let audio = Arc::new(Mutex::new(Backend::default()));
        let service = Service::with_stores(
            Box::new(TestCollection(Library {
                folder: Some("first".into()),
                tracks: vec![track("track"), track("next")],
                ..Library::default()
            })),
            Box::new(TestAudio(audio.clone())),
            None,
            db.clone(),
            db.clone(),
        )
        .unwrap();
        let player = Player {
            service: Arc::new(service),
            audio,
            history: Arc::new(TestHistory::default()),
        };
        (player, db)
    };
    let (player, db) = create();
    let state = player.play("track");
    player.position(2.0);
    let volume = player.command(Command::SetVolume { volume: 0.35 });
    assert_eq!(volume.phase, Phase::Playing);
    assert_eq!(volume.position_secs, 2.0);
    assert_eq!(volume.volume, 0.35);
    assert!(volume.state_revision > state.state_revision);

    let pause = player.command(Command::Pause);
    let muted = player.command(Command::SetMuted { muted: true });
    assert!(muted.muted);
    assert_eq!(muted.phase, Phase::Paused);
    assert_eq!(muted.position_secs, 2.0);
    assert!(muted.state_revision > pause.state_revision);
    assert_eq!(player.command(Command::State), muted);
    assert_eq!(player.command(Command::SetMuted { muted: true }), muted);
    assert_eq!(db.load_audio_settings().unwrap().volume, 0.35);
    assert!(db.load_audio_settings().unwrap().muted);
    assert_eq!(player.audio.lock().unwrap().volume, 0.35);
    assert!(player.audio.lock().unwrap().muted);

    for volume in [f64::NAN, f64::INFINITY, -0.1, 1.01] {
        assert!(player
            .service
            .execute(Command::SetVolume { volume })
            .is_err());
    }
    assert_eq!(player.command(Command::State), muted);
    let stopped = player.command(Command::Stop);
    assert_eq!(stopped.volume, 0.35);
    assert!(stopped.muted);
    let snapshot = player.service.observe_playback(Instant::now()).unwrap();
    assert_eq!(snapshot.playback, stopped);
    drop(player);
    drop(db);

    let (restarted, _) = create();
    assert_eq!(restarted.command(Command::State).volume, 0.35);
    assert_eq!(restarted.audio.lock().unwrap().volume, 0.35);
    assert!(restarted.audio.lock().unwrap().muted);
    let playing = restarted.play("track");
    assert_eq!(playing.volume, 0.35);
    assert!(playing.muted);
    restarted.finish(20.0);
    let next = restarted.command(Command::SetMuted { muted: false });
    assert_eq!(next.track_id.as_deref(), Some("next"));
    assert_eq!(next.volume, 0.35);
    assert!(!next.muted);
}

#[test]
fn output_settings_keep_previous_state_after_backend_or_storage_failure() {
    let profile = tempfile::tempdir().unwrap();
    let db = Arc::new(crate::DeviceDatabase::open(profile.path()).unwrap());
    let audio = Arc::new(Mutex::new(Backend::default()));
    let service = Service::with_stores(
        Box::new(TestCollection(Library::default())),
        Box::new(TestAudio(audio.clone())),
        None,
        db.clone(),
        db.clone(),
    )
    .unwrap();
    audio.lock().unwrap().reject_volume = true;
    assert_eq!(
        service
            .execute(Command::SetVolume { volume: 0.4 })
            .err()
            .as_deref(),
        Some("volume rejected")
    );
    assert_eq!(db.load_audio_settings().unwrap().volume, 1.0);
    audio.lock().unwrap().reject_volume = false;

    let sql = rusqlite::Connection::open(db.database_path()).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER reject_settings BEFORE INSERT ON user_preferences
        BEGIN SELECT RAISE(ABORT, 'settings write failed'); END;",
    )
    .unwrap();
    assert!(service
        .execute(Command::SetVolume { volume: 0.4 })
        .err()
        .unwrap()
        .contains("settings write failed"));
    assert_eq!(audio.lock().unwrap().volume, 1.0);
    let Reply::Playback(state) = service.execute(Command::State).unwrap() else {
        panic!("expected playback state");
    };
    assert_eq!(state.volume, 1.0);
    assert_eq!(state.state_revision, 0);
    audio.lock().unwrap().reject_volume_restore = true;
    let error = service
        .execute(Command::SetVolume { volume: 0.4 })
        .err()
        .unwrap();
    assert!(error.contains("settings write failed") && error.contains("volume rejected"));
    assert_eq!(audio.lock().unwrap().volume, 0.4);
    assert_eq!(db.load_audio_settings().unwrap().volume, 1.0);

    sql.execute("DROP TRIGGER reject_settings", []).unwrap();
    assert!(service.execute(Command::SetVolume { volume: 0.4 }).is_ok());
    assert_eq!(audio.lock().unwrap().volume, 0.4);
    assert_eq!(db.load_audio_settings().unwrap().volume, 0.4);
}

#[test]
fn repeat_wraps_in_both_directions_and_one_takes_precedence_over_queue() {
    let player = Player::new(&["a", "b", "c"]);
    player.play("a");
    let state = player.command(Command::SetRepeatMode {
        mode: RepeatMode::All,
    });
    assert!(state.can_previous);
    assert_eq!(
        player.command(Command::Previous).track_id.as_deref(),
        Some("c")
    );
    player.finish(1.0);
    assert_eq!(
        player.command(Command::State).track_id.as_deref(),
        Some("a")
    );
    let state = player.command(Command::SetRepeatMode {
        mode: RepeatMode::Off,
    });
    assert!(!state.can_previous);
    assert_eq!(
        player.command(Command::Previous).track_id.as_deref(),
        Some("a")
    );

    player.command(Command::SetRepeatMode {
        mode: RepeatMode::One,
    });
    player.add_next(&["c"], QueueInsertPosition::Next);
    player.finish(1.0);
    let repeated = player.command(Command::State);
    assert_eq!(repeated.track_id.as_deref(), Some("a"));
    assert_eq!(repeated.queue_len, 1);
    assert_eq!(player.command(Command::Next).track_id.as_deref(), Some("c"));
    assert_eq!(player.command(Command::Next).track_id.as_deref(), Some("b"));
    assert_eq!(player.command(Command::Next).track_id.as_deref(), Some("c"));
    assert_eq!(player.command(Command::Next).phase, Phase::Stopped);
}

#[test]
fn instant_eof_observations_have_a_fixed_transition_budget() {
    for (repeat, attempts) in [
        (RepeatMode::One, 2),
        (RepeatMode::All, 1 + MAX_IMMEDIATE_TRANSITIONS),
    ] {
        let player = Player::new(&["a", "b"]);
        player.play("a");
        player.command(Command::SetRepeatMode { mode: repeat });
        player.audio.lock().unwrap().instant_end = true;
        player.finish(0.0);
        let state = player
            .service
            .observe_playback(Instant::now())
            .unwrap()
            .playback;
        assert_eq!(state.phase, Phase::Stopped);
        assert_eq!(player.audio.lock().unwrap().attempts.len(), attempts);
        player.command(Command::State);
        assert_eq!(player.audio.lock().unwrap().attempts.len(), attempts);
    }
}

#[test]
fn fourth_eof_transition_may_finish_on_a_playing_track() {
    let player = Player::new(&["a", "b", "c"]);
    player.play("a");
    player.add_next(&["b", "b", "b"], QueueInsertPosition::End);
    player.audio.lock().unwrap().short_track = Some("b".into());
    // A -> three queued Bs -> C, which is next in the new library order.
    player
        .service
        .publish(Library {
            folder: Some("first".into()),
            tracks: vec![track("a"), track("c"), track("b")],
            ..Library::default()
        })
        .unwrap();
    player.finish(1.0);
    let state = player.command(Command::State);
    assert_eq!(state.phase, Phase::Playing);
    assert_eq!(state.track_id.as_deref(), Some("c"));
    assert_eq!(
        player.audio.lock().unwrap().attempts,
        ["a", "b", "b", "b", "c"]
    );
}

#[test]
fn shuffle_keeps_the_current_track_anchored_and_has_deterministic_history() {
    let player = Player::new(&["a", "b", "c", "d", "e"]);
    player.play("c");
    let shuffled = player.command(Command::SetShuffle { enabled: true });
    assert!(shuffled.shuffle);
    let queue = player.queue(Command::GetQueue);
    assert_eq!(queue.current_index, Some(0));
    assert_eq!(queue.context_tracks[0], "c");
    let next = &queue.context_tracks[1];
    assert_eq!(player.command(Command::Next).track_id.as_ref(), Some(next));
    assert_eq!(
        player.command(Command::Previous).track_id.as_deref(),
        Some("c")
    );
    assert_eq!(player.command(Command::Next).track_id.as_ref(), Some(next));

    player.position(3.5);
    assert!(player.command(Command::State).can_previous);
    let restarted = player.command(Command::Previous);
    assert_eq!(restarted.track_id.as_ref(), Some(next));
    assert_eq!(restarted.position_secs, 0.0);
    player.command(Command::Previous);
    player.command(Command::SetShuffle { enabled: false });
    let unshuffled = player.queue(Command::GetQueue);
    assert_eq!(unshuffled.context_tracks, ["a", "b", "c", "d", "e"]);
    assert_eq!(unshuffled.current_index, Some(2));
    player.command(Command::SetShuffle { enabled: true });
    assert_eq!(
        player.queue(Command::GetQueue).context_tracks,
        queue.context_tracks
    );

    let other = Player::new(&["a", "b", "c", "d", "e"]);
    other.command(Command::SetShuffle { enabled: true });
    other.play("c");
    assert_eq!(
        other.queue(Command::GetQueue).context_tracks,
        queue.context_tracks
    );
}

#[test]
fn queue_insertion_and_editing_are_visible_while_paused_and_override_context() {
    let player = Player::new(&["one", "two", "three"]);
    player.play("three");
    let paused = player.command(Command::Pause);
    assert!(!paused.can_next && paused.can_previous);
    let end = player.add_next(&["one", "one"], QueueInsertPosition::End);
    assert_ne!(end.up_next[0].item_id, end.up_next[1].item_id);
    let inserted = player.add_next(&["two"], QueueInsertPosition::Next);
    assert_eq!(inserted.up_next[0].track_id, "two");
    let edited = player.queue(Command::QueueMove {
        from: Some(2),
        to: Some(1),
        item_id: None,
        delta: None,
        expected_revision: None,
    });
    assert_eq!(edited.up_next[1].item_id, end.up_next[1].item_id);
    let edited = player.queue(Command::QueueRemove {
        index: None,
        item_id: Some(end.up_next[0].item_id.clone()),
    });
    assert_eq!(edited.up_next.len(), 2);
    let state = player.command(Command::State);
    assert_eq!(state.phase, Phase::Paused);
    assert!(state.can_next && state.can_previous);
    assert!(state.state_revision > paused.state_revision);
    assert_eq!(
        player.command(Command::Next).track_id.as_deref(),
        Some("two")
    );
    assert_eq!(player.queue(Command::GetQueue).current_index, None);
    assert_eq!(
        player.command(Command::Previous).track_id.as_deref(),
        Some("three")
    );
    assert_eq!(player.queue(Command::GetQueue).current_index, Some(2));
    assert!(player.queue(Command::QueueClear).up_next.is_empty());
    assert!(!player.command(Command::State).can_next);
}

#[test]
fn queue_skips_unavailable_items_and_isolated_source_switch_clears_queue() {
    let player = Player::new(&["a", "b", "c"]);
    player.play("a");
    player.add_next(&["b", "c"], QueueInsertPosition::End);
    player
        .service
        .publish(Library {
            folder: Some("first".into()),
            tracks: vec![track("a"), track("c")],
            ..Library::default()
        })
        .unwrap();
    assert!(!player.queue(Command::GetQueue).up_next[0].available);
    assert_eq!(player.command(Command::Next).track_id.as_deref(), Some("c"));
    assert_eq!(player.command(Command::State).queue_len, 0);

    player.add_next(&["a"], QueueInsertPosition::End);
    player
        .service
        .execute(Command::SetFolder {
            path: "other".into(),
        })
        .unwrap();
    let state = player.command(Command::State);
    assert_eq!(state.phase, Phase::Stopped);
    assert!(!state.can_next);
    assert!(player.queue(Command::GetQueue).up_next.is_empty());
}

#[test]
fn queue_play_item_consumes_only_the_selected_item_and_resumes_context() {
    let player = Player::new(&["a", "b", "x"]);
    player.command(Command::PlayContext {
        kind: PlaybackContextKind::Playlist,
        id: Some("mix".into()),
        name: Some("Mix".into()),
        track_ids: Some(vec!["a".into(), "b".into()]),
        start_track_id: None,
    });
    let queue = player.add_next(&["x"], QueueInsertPosition::Next);
    let play = |revision| Command::QueuePlayItem {
        item_id: queue.up_next[0].item_id.clone(),
        expected_revision: Some(revision),
    };
    let error = player
        .service
        .execute(play(queue.revision - 1))
        .err()
        .unwrap();
    assert!(error.contains("Stale queue revision"));
    assert_eq!(player.queue(Command::GetQueue), queue);

    let played = player.command(play(queue.revision));
    assert_eq!(played.track_id.as_deref(), Some("x"));
    assert_eq!(played.context_name.as_deref(), Some("Mix"));
    let after = player.queue(Command::GetQueue);
    assert!(after.up_next.is_empty());
    assert_eq!(after.context, queue.context);
    assert_eq!(after.context_tracks, ["a", "b"]);
    assert_eq!(after.next_context_index, Some(1));
    assert!(after.revision > queue.revision);
    assert_eq!(after.revision, played.state_revision);
    assert_eq!(player.command(Command::Next).track_id.as_deref(), Some("b"));
    assert_eq!(player.audio.lock().unwrap().attempts, ["a", "x", "b"]);
}

#[test]
fn queue_play_context_index_jumps_to_the_exact_occurrence() {
    let player = Player::new(&["a", "b", "c", "x"]);
    player.command(Command::PlayContext {
        kind: PlaybackContextKind::Playlist,
        id: Some("mix".into()),
        name: Some("Mix".into()),
        track_ids: Some(vec!["a".into(), "b".into(), "a".into(), "c".into()]),
        start_track_id: Some("b".into()),
    });
    let queue = player.add_next(&["x"], QueueInsertPosition::Next);
    let jump = |index, expected_revision| Command::QueuePlayContextIndex {
        index,
        expected_revision,
    };
    for command in [
        jump(2, Some(queue.revision - 1)),
        jump(4, Some(queue.revision)),
    ] {
        assert!(player.service.execute(command).is_err());
        assert_eq!(player.queue(Command::GetQueue), queue);
    }

    assert_eq!(
        player
            .command(jump(2, Some(queue.revision)))
            .track_id
            .as_deref(),
        Some("a")
    );
    let after = player.queue(Command::GetQueue);
    assert_eq!(after.current_index, Some(2));
    assert_eq!(after.next_context_index, Some(3));
    assert_eq!(after.context, queue.context);
    assert_eq!(after.context_tracks, ["a", "b", "a", "c"]);
    assert_eq!(after.up_next, queue.up_next);
    assert!(after.revision > queue.revision);
    assert_eq!(
        player.command(Command::Previous).track_id.as_deref(),
        Some("b")
    );

    player.queue(Command::QueueClear);
    player.command(jump(2, None));
    assert_eq!(player.command(Command::Next).track_id.as_deref(), Some("c"));
}

#[test]
fn ab_loop_observes_only_played_audio_and_clears_on_navigation_or_stop() {
    let player = Player::new(&["a", "b"]);
    player.play("a");
    player.command(Command::SetAbLoop {
        start_secs: Some(2.0),
        end_secs: Some(8.0),
    });
    player.position(8.5);
    let snapshot = player
        .service
        .observe_playback(player.last_checkpoint() + CHECKPOINT_INTERVAL)
        .unwrap();
    assert_eq!(snapshot.playback.position_secs, 2.0);
    assert_eq!(player.checkpoints().last().unwrap().listened_ms, 8_000);
    assert!(snapshot.playback.ab_loop.is_some());

    player.position(4.5);
    let next = player.command(Command::Next);
    assert!(next.ab_loop.is_none());
    assert_eq!(player.checkpoints().last().unwrap().listened_ms, 10_500);
    for (start_secs, end_secs) in [
        (Some(-1.0), None),
        (Some(1.0), Some(1.05)),
        (Some(1.0), Some(21.0)),
    ] {
        assert!(player
            .service
            .execute(Command::SetAbLoop {
                start_secs,
                end_secs
            })
            .is_err());
    }
    player.command(Command::Pause);
    player.command(Command::SetAbLoop {
        start_secs: Some(1.0),
        end_secs: None,
    });
    assert!(player.command(Command::Stop).ab_loop.is_none());
    assert!(player
        .service
        .execute(Command::SetAbLoop {
            start_secs: Some(1.0),
            end_secs: None
        })
        .is_err());
}

#[test]
fn sleep_timer_stops_at_eof_or_pauses_and_resumes_with_the_loop() {
    let player = Player::new(&["a", "b"]);
    player.play("a");
    player.command(Command::SetRepeatMode {
        mode: RepeatMode::One,
    });
    player.add_next(&["b"], QueueInsertPosition::Next);
    player.command(Command::SetSleepTimer {
        minutes: None,
        after_current_track: true,
    });
    player.finish(20.0);
    let stopped = player
        .service
        .observe_playback(Instant::now())
        .unwrap()
        .playback;
    assert_eq!(stopped.phase, Phase::Stopped);
    assert_eq!(stopped.queue_len, 1);
    assert!(stopped.sleep_timer.is_none());
    assert_eq!(stopped.last_position_secs, Some(20.0));
    assert_eq!(player.checkpoints().last().unwrap().listened_ms, 20_000);
    assert_eq!(player.audio.lock().unwrap().attempts, ["a"]);

    player.play("a");
    player.command(Command::SetAbLoop {
        start_secs: Some(1.0),
        end_secs: Some(8.0),
    });
    let timer = player.command(Command::SetSleepTimer {
        minutes: Some(1),
        after_current_track: false,
    });
    assert_eq!(timer.sleep_timer.unwrap().remaining_secs, Some(60));
    player.position(6.25);
    let due = player.last_checkpoint() + Duration::from_secs(60);
    let paused = player.service.observe_playback(due).unwrap().playback;
    assert_eq!(paused.phase, Phase::Paused);
    assert_eq!(paused.track_id.as_deref(), Some("a"));
    assert_eq!(paused.position_secs, 6.25);
    assert!(paused.sleep_timer.is_none() && paused.ab_loop.is_some());
    assert_eq!(paused.last_position_secs, Some(6.25));
    assert_eq!(player.checkpoints().last().unwrap().listened_ms, 6_250);
    assert_eq!(
        player
            .service
            .user_data
            .load_resume_state()
            .unwrap()
            .unwrap()
            .position_secs,
        6.25
    );
    let resumed = player.command(Command::Resume);
    assert_eq!(resumed.phase, Phase::Playing);
    assert_eq!(resumed.track_id, paused.track_id);
    assert_eq!(resumed.ab_loop, paused.ab_loop);
    assert_eq!(resumed.position_secs, paused.position_secs);
    assert_eq!(player.queue(Command::GetQueue).current_index, Some(0));
}

#[test]
fn sleep_timer_rejects_combined_minutes_and_after_current_track() {
    let player = Player::new(&["a"]);
    player.play("a");
    let before = player.command(Command::SetSleepTimer {
        minutes: None,
        after_current_track: true,
    });
    let error = player
        .service
        .execute(Command::SetSleepTimer {
            minutes: Some(10),
            after_current_track: true,
        })
        .err()
        .unwrap();
    assert_eq!(
        error,
        "Выберите либо таймер в минутах, либо остановку после текущего трека."
    );
    assert_eq!(player.command(Command::State), before);
}

#[test]
fn ab_loop_with_b_at_eof_restarts_before_advancing() {
    assert_ab_loop_restarts_at_eof(20.0, 1.0);
}

#[test]
fn ab_loop_with_b_near_eof_at_double_speed_restarts_before_advancing() {
    assert_ab_loop_restarts_at_eof(19.9, 2.0);
}

fn assert_ab_loop_restarts_at_eof(end_secs: f64, speed: f64) {
    let player = Player::new(&["a", "b"]);
    player.play("a");
    player.add_next(&["b"], QueueInsertPosition::Next);
    player.command(Command::SetPlaybackSpeed { speed });
    let looped = player.command(Command::SetAbLoop {
        start_secs: Some(3.0),
        end_secs: Some(end_secs),
    });
    player.position(19.6);
    player.command(Command::State);
    player.finish(20.0);
    let restarted = player.command(Command::State);
    assert_eq!(restarted.phase, Phase::Playing);
    assert_eq!(restarted.track_id.as_deref(), Some("a"));
    assert_eq!(restarted.position_secs, 3.0);
    assert_eq!(restarted.ab_loop, looped.ab_loop);
    assert_eq!(restarted.queue_len, 1);
    assert_eq!(player.audio.lock().unwrap().attempts, ["a", "a"]);
}

#[test]
fn ab_loop_eof_restarts_keep_one_cumulative_listening_session() {
    let player = Player::new(&["a"]);
    player.play("a");
    player.command(Command::SetAbLoop {
        start_secs: Some(3.0),
        end_secs: Some(20.0),
    });
    let session = player.active_session_id();
    for _ in 0..3 {
        player.finish(20.0);
        let playback = player.command(Command::State);
        assert_eq!(playback.position_secs, 3.0);
        assert_eq!(playback.phase, Phase::Playing);
        assert_eq!(player.active_session_id(), session);
        player.command(Command::Resume); // Force a checkpoint between loop iterations.
    }
    player.position(4.0);
    player.command(Command::Stop);
    let history = player.checkpoints();
    assert!(history.iter().all(|entry| entry.session_id == session));
    assert_eq!(
        history
            .iter()
            .map(|entry| entry.listened_ms)
            .collect::<Vec<_>>(),
        [20_000, 37_000, 54_000, 55_000]
    );
}

#[test]
fn ab_loop_eof_restart_stops_the_decoder_when_its_seek_fails() {
    let player = Player::new(&["a", "b"]);
    player.play("a");
    player.command(Command::SetAbLoop {
        start_secs: Some(3.0),
        end_secs: Some(20.0),
    });
    player.audio.lock().unwrap().reject_seek = true;
    player.finish(20.0);
    let playback = player.command(Command::State);
    assert_eq!(playback.phase, Phase::Error);
    assert_eq!(playback.error.as_deref(), Some("seek rejected"));
    assert_eq!(player.command(Command::State).phase, Phase::Error);
    let audio = player.audio.lock().unwrap();
    assert_eq!(audio.attempts, ["a", "a"]);
    assert_eq!(audio.state.phase, Phase::Stopped);
    assert!(audio.state.track_id.is_none());
    let session = lock(&player.service.session).unwrap();
    assert!(session.playing_root.is_none());
    assert!(session.transport.listening.is_none());
}

#[test]
fn ab_loop_restart_budget_preserves_the_queue_when_the_decoder_ends_immediately() {
    let player = Player::new(&["a", "b"]);
    player.play("a");
    player.add_next(&["b"], QueueInsertPosition::Next);
    player.command(Command::SetAbLoop {
        start_secs: Some(3.0),
        end_secs: Some(20.0),
    });
    player.audio.lock().unwrap().instant_end = true;
    player.finish(20.0);
    let stopped = player.command(Command::State);
    assert_eq!(stopped.phase, Phase::Stopped);
    assert_eq!(stopped.queue_len, 1);
    assert_eq!(
        player.audio.lock().unwrap().attempts,
        ["a"; MAX_IMMEDIATE_TRANSITIONS + 1]
    );
}

#[test]
fn shuffle_uses_the_context_cursor_while_a_queue_item_plays() {
    let player = Player::new(&["a", "b", "c", "d"]);
    player.play("b");
    player.add_next(&["d"], QueueInsertPosition::Next);
    assert_eq!(player.command(Command::Next).track_id.as_deref(), Some("d"));
    let queue = player.queue(Command::GetQueue);
    assert_eq!(queue.current_index, None);
    assert_eq!(queue.next_context_index, Some(2));
    player.command(Command::SetShuffle { enabled: true });
    let shuffled = player.queue(Command::GetQueue);
    assert_eq!(shuffled.context_tracks[0], "b");
    assert_eq!(shuffled.current_index, None);
    player.command(Command::SetShuffle { enabled: false });
    assert_eq!(player.queue(Command::GetQueue).next_context_index, Some(2));
    assert_eq!(player.command(Command::Next).track_id.as_deref(), Some("c"));
}

#[test]
fn queue_moves_relative_to_the_live_item_position_and_rejects_stale_revisions() {
    let player = Player::new(&["a", "b", "c", "d"]);
    let original = player.add_next(&["b", "c"], QueueInsertPosition::End);
    let id = original.up_next[1].item_id.clone();
    let changed = player.add_next(&["a"], QueueInsertPosition::Next);
    let movement = |revision| Command::QueueMove {
        from: None,
        to: None,
        item_id: Some(id.clone()),
        delta: Some(-1),
        expected_revision: revision,
    };
    assert!(player
        .service
        .execute(movement(Some(original.revision)))
        .err()
        .unwrap()
        .contains("Stale queue revision"));
    assert_eq!(player.queue(Command::GetQueue), changed);
    let edited = player.queue(movement(Some(changed.revision)));
    assert_eq!(
        edited
            .up_next
            .iter()
            .map(|item| item.track_id.as_str())
            .collect::<Vec<_>>(),
        ["a", "c", "b"]
    );
}

#[test]
fn clear_history_baselines_the_active_session_at_the_live_playhead() {
    let player = Player::new(&["a"]);
    player.play("a");
    let first_id = player.active_session_id();
    player.position(5.0);
    player
        .service
        .execute(Command::ClearListeningHistory)
        .unwrap();
    let new_id = player.active_session_id();
    assert_ne!(first_id, new_id);
    player.position(8.0);
    player.command(Command::Stop);
    let history = player.checkpoints();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].session_id, new_id);
    assert_eq!(history[0].listened_ms, 3_000);
}

#[test]
fn explicit_play_wins_over_an_expired_timer_and_stale_eof() {
    let player = Player::new(&["a", "b"]);
    player.play("a");
    player.command(Command::SetSleepTimer {
        minutes: Some(1),
        after_current_track: false,
    });
    lock(&player.service.session)
        .unwrap()
        .transport
        .sleep_timer
        .as_mut()
        .unwrap()
        .deadline = Some(Instant::now());
    player.finish(4.0);
    let playing = player.play("b");
    assert_eq!(playing.track_id.as_deref(), Some("b"));
    assert_eq!(playing.phase, Phase::Playing);
    let paused = player.command(Command::State);
    assert_eq!(paused.phase, Phase::Paused);
    assert_eq!(paused.track_id.as_deref(), Some("b"));
    assert_eq!(player.checkpoints()[0].listened_ms, 4_000);
}

#[test]
fn speed_tracks_wall_time_and_dsp_applies_on_track_start_and_live_changes() {
    let player = Player::new(&["a", "b"]);
    {
        let mut session = lock(&player.service.session).unwrap();
        let tracks = &mut Arc::make_mut(&mut session.library).tracks;
        tracks[0].replaygain_track_db = Some(-4.0);
        tracks[0].replaygain_album_db = Some(-8.0);
        tracks[1].replaygain_track_db = Some(-3.0);
    }
    player
        .service
        .execute(Command::SetReplayGain {
            mode: ReplayGainMode::Album,
        })
        .unwrap();
    player.play("a");
    assert_eq!(player.audio.lock().unwrap().dsp.last().unwrap().0, -8.0);
    player.position(2.0);
    let speed = player.command(Command::SetPlaybackSpeed { speed: 2.0 });
    assert_eq!(speed.speed, 2.0);
    assert_eq!(player.audio.lock().unwrap().speed, 2.0);
    assert_eq!(player.checkpoints().last().unwrap().listened_ms, 2_000);
    player.position(6.0);
    player
        .service
        .execute(Command::SetReplayGain {
            mode: ReplayGainMode::Track,
        })
        .unwrap();
    assert_eq!(player.checkpoints().last().unwrap().listened_ms, 4_000);
    assert_eq!(player.audio.lock().unwrap().dsp.last().unwrap().0, -4.0);
    player
        .service
        .execute(Command::SetEqualizer {
            enabled: true,
            preset: "rock".into(),
            bands: None,
        })
        .unwrap();
    assert_eq!(
        player.audio.lock().unwrap().dsp.last().unwrap().1.bands,
        EqualizerSettings::preset_bands("rock").unwrap()
    );
    player.audio.lock().unwrap().reject_dsp = true;
    assert!(player
        .service
        .execute(Command::SetReplayGain {
            mode: ReplayGainMode::Off
        })
        .is_err());
    let settings = player.service.user_data.load_audio_settings().unwrap();
    assert_eq!(settings.speed, 2.0);
    assert_eq!(settings.replay_gain, ReplayGainMode::Track);
    assert!(settings.equalizer.enabled);
    player.audio.lock().unwrap().reject_dsp = false;
    player
        .service
        .execute(Command::SetReplayGain {
            mode: ReplayGainMode::Album,
        })
        .unwrap();
    player.command(Command::Next);
    assert_eq!(player.audio.lock().unwrap().dsp.last().unwrap().0, -3.0);
}

#[test]
fn saved_resume_position_is_source_scoped_and_used_after_restart() {
    let player = Player::new(&["a", "b"]);
    player.play("a");
    player.position(3.5);
    let paused = player.command(Command::Pause);
    assert_eq!(paused.last_position_secs, Some(3.5));
    player.command(Command::Resume);
    player.position(7.5);
    player
        .service
        .observe_playback(player.last_checkpoint() + CHECKPOINT_INTERVAL);
    assert_eq!(
        player
            .service
            .user_data
            .load_resume_state()
            .unwrap()
            .unwrap()
            .position_secs,
        7.5
    );
    player.position(11.25);
    assert_eq!(
        player.command(Command::Stop).last_position_secs,
        Some(11.25)
    );

    player
        .service
        .execute(Command::SetFolder {
            path: "second".into(),
        })
        .unwrap();
    let stopped = player.command(Command::State);
    assert!(stopped.last_track_id.is_none() && stopped.last_position_secs.is_none());
    assert!(player.service.execute(Command::ResumeLastPlayback).is_err());

    let restarted = Service::with_stores(
        Box::new(TestCollection(Library {
            folder: Some("first".into()),
            tracks: vec![track("a"), track("b")],
            ..Library::default()
        })),
        Box::new(TestAudio(player.audio.clone())),
        None,
        player.history.clone(),
        player.service.user_data.clone(),
    )
    .unwrap();
    let Reply::Playback(resumed) = restarted.execute(Command::ResumeLastPlayback).unwrap() else {
        panic!("expected playback state");
    };
    assert_eq!(resumed.track_id.as_deref(), Some("a"));
    assert_eq!(resumed.position_secs, 11.25);
    assert_eq!(resumed.phase, Phase::Playing);
}

#[test]
fn failed_resume_seek_stops_playback_and_preserves_saved_position() {
    let player = Player::new(&["a", "b"]);
    player.play("a");
    player.position(12.5);
    assert_eq!(player.command(Command::Stop).last_position_secs, Some(12.5));
    let Reply::Queue(queue_before) = player.service.execute(Command::GetQueue).unwrap() else {
        panic!("expected queue state");
    };
    assert_eq!(queue_before.current_index, None);

    player.audio.lock().unwrap().reject_seek = true;
    assert_eq!(
        player
            .service
            .execute(Command::ResumeLastPlayback)
            .err()
            .as_deref(),
        Some("seek rejected")
    );
    assert_eq!(player.audio.lock().unwrap().state.phase, Phase::Stopped);
    let stopped = player.command(Command::State);
    assert_eq!(stopped.phase, Phase::Stopped);
    assert_eq!(stopped.last_track_id.as_deref(), Some("a"));
    assert_eq!(stopped.last_position_secs, Some(12.5));
    let Reply::Queue(queue_after_fail) = player.service.execute(Command::GetQueue).unwrap() else {
        panic!("expected queue state");
    };
    assert_eq!(queue_after_fail.current_index, None);
    assert_eq!(queue_after_fail.context, queue_before.context);
    assert_eq!(queue_after_fail.context_tracks, queue_before.context_tracks);
    assert_eq!(
        player
            .service
            .user_data
            .load_resume_state()
            .unwrap()
            .unwrap()
            .position_secs,
        12.5
    );

    player.audio.lock().unwrap().reject_seek = false;
    let resumed = player.command(Command::ResumeLastPlayback);
    assert_eq!(resumed.phase, Phase::Playing);
    assert_eq!(resumed.track_id.as_deref(), Some("a"));
    assert_eq!(resumed.position_secs, 12.5);
    let Reply::Queue(queue_after_resume) = player.service.execute(Command::GetQueue).unwrap()
    else {
        panic!("expected queue state");
    };
    assert_eq!(queue_after_resume.current_index, Some(0));
}

#[test]
fn history_mutations_discard_failed_retries_and_rotate_active_sessions() {
    let player = Player::new(&["a", "b"]);
    player.play("a");
    let first_id = player.active_session_id();
    player.position(1.0);
    player.command(Command::Pause);
    player.command(Command::Resume);
    *player.history.failures.lock().unwrap() = 1;
    player.position(2.0);
    player.command(Command::Next);
    assert_eq!(
        lock(&player.service.session)
            .unwrap()
            .transport
            .pending
            .len(),
        1
    );
    assert!(matches!(
        player
            .service
            .execute(Command::DeleteHistoryEntry {
                session_id: first_id.clone(),
            })
            .unwrap(),
        Reply::Deleted(true)
    ));
    player
        .service
        .observe_playback(player.last_checkpoint() + CHECKPOINT_INTERVAL);
    assert!(player.checkpoints().is_empty());

    let second_id = player.active_session_id();
    player.position(1.25);
    player.command(Command::Pause);
    player.command(Command::Resume);
    assert!(matches!(
        player
            .service
            .execute(Command::DeleteHistoryEntry {
                session_id: second_id.clone(),
            })
            .unwrap(),
        Reply::Deleted(true)
    ));
    let third_id = player.active_session_id();
    assert_ne!(second_id, third_id);
    player.position(2.25);
    player.command(Command::Pause);
    assert_eq!(player.checkpoints().last().unwrap().listened_ms, 1_000);

    player.command(Command::Resume);
    *player.history.failures.lock().unwrap() = 1;
    player.position(2.75);
    player.command(Command::Previous);
    assert_eq!(
        lock(&player.service.session)
            .unwrap()
            .transport
            .pending
            .len(),
        1
    );
    let fourth_id = player.active_session_id();
    assert!(matches!(
        player
            .service
            .execute(Command::ClearListeningHistory)
            .unwrap(),
        Reply::Cleared(1)
    ));
    let fifth_id = player.active_session_id();
    assert_ne!(fourth_id, fifth_id);
    player.finish(0.75);
    assert_eq!(
        player.command(Command::State).track_id.as_deref(),
        Some("b")
    );
    let checkpoints = player.checkpoints();
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0].session_id, fifth_id);
    assert_eq!(checkpoints[0].listened_ms, 750);
}

#[test]
fn invalid_commands_do_not_discard_an_eof_already_sampled_from_the_backend() {
    let player = Player::new(&["a", "b"]);
    player.play("a");
    player.finish(2.0);
    assert!(player
        .service
        .execute(Command::SetVolume { volume: f64::NAN })
        .is_err());
    assert_eq!(
        player.command(Command::State).track_id.as_deref(),
        Some("b")
    );
    assert_eq!(player.checkpoints()[0].listened_ms, 2_000);
}

#[test]
fn queued_decode_errors_report_the_track_that_failed() {
    let player = Player::new(&["a", "b", "c"]);
    player.play("a");
    player.add_next(&["c"], QueueInsertPosition::Next);
    player.audio.lock().unwrap().failed_track = Some("c".into());
    player.finish(1.0);
    let failed = player.command(Command::State);
    assert_eq!(failed.track_id.as_deref(), Some("c"));
    assert_eq!(failed.phase, Phase::Error);
    assert_eq!(failed.error.as_deref(), Some("cannot decode"));
    assert_eq!(player.command(Command::Next).track_id.as_deref(), Some("b"));
}

#[test]
fn persisted_speed_and_dsp_start_up_and_dsp_save_failure_restores_previous_gain() {
    let profile = tempfile::tempdir().unwrap();
    let db = Arc::new(crate::DeviceDatabase::open(profile.path()).unwrap());
    let initial = AudioSettings {
        speed: 1.25,
        replay_gain: ReplayGainMode::Album,
        equalizer: EqualizerSettings {
            enabled: true,
            preset: "vocal".into(),
            bands: EqualizerSettings::preset_bands("vocal").unwrap(),
        },
        ..AudioSettings::default()
    };
    db.save_audio_settings(&initial).unwrap();
    let audio = Arc::new(Mutex::new(Backend::default()));
    let service = Service::with_stores(
        Box::new(TestCollection(Library {
            folder: Some("first".into()),
            tracks: vec![Track {
                replaygain_album_db: Some(-6.0),
                ..track("a")
            }],
            ..Library::default()
        })),
        Box::new(TestAudio(audio.clone())),
        None,
        db.clone(),
        db.clone(),
    )
    .unwrap();
    {
        let backend = audio.lock().unwrap();
        assert_eq!(backend.speed, 1.25);
        assert_eq!(backend.dsp, [(0.0, initial.equalizer.clone())]);
    }
    service
        .execute(Command::Play {
            id: "a".into(),
            expected_source_key: None,
        })
        .unwrap();
    assert_eq!(audio.lock().unwrap().dsp.last().unwrap().0, -6.0);
    let sql = rusqlite::Connection::open(db.database_path()).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER fail_audio_save BEFORE INSERT ON user_preferences
        WHEN NEW.key = 'audio' BEGIN SELECT RAISE(ABORT, 'audio save failed'); END;",
    )
    .unwrap();
    let error = service
        .execute(Command::SetReplayGain {
            mode: ReplayGainMode::Off,
        })
        .err()
        .unwrap();
    assert!(error.contains("audio save failed"));
    assert_eq!(db.load_audio_settings().unwrap(), initial);
    let backend = audio.lock().unwrap();
    assert_eq!(
        backend.dsp[2..],
        [(0.0, initial.equalizer.clone()), (-6.0, initial.equalizer)]
    );
}
