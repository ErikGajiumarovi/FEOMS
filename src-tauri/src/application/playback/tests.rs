use super::*;
use crate::application::{
    listening::{ListenEntry, ListeningHistory},
    ports::{Audio, Collection},
};
use crate::domain::DriveFolder;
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
    failed_track: Option<String>,
    end_on_seek: Option<f64>,
    attempts: Vec<String>,
}

struct TestAudio(Arc<Mutex<Backend>>);

impl Audio for TestAudio {
    fn play(&mut self, id: &str, _: &Path) -> Result<(), String> {
        let mut backend = self.0.lock().unwrap();
        backend.attempts.push(id.into());
        backend.finished = None;
        backend.end_on_state = (backend.short_track.as_deref() == Some(id)).then_some(0.125);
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
        backend.state.position_secs = seconds;
        backend.end_on_state = backend.end_on_seek.take();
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
        self.command(Command::Play { id: id.into() })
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
