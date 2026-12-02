use super::catalog::LibraryFilter;
use super::listening::ListeningStore;
use super::store::validate_position;
use super::{lock, now_unix, Command, Reply, Service, Session};
use crate::domain::{
    AbLoop, AudioSettings, EqualizerSettings, Library, Phase, Playback, PlaybackContextInfo,
    PlaybackContextKind, QueueItem, QueueState, RepeatMode, ReplayGainMode, ResumeState,
    SleepTimerState, Track,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use uuid::Uuid;

const OBSERVE_INTERVAL: Duration = Duration::from_millis(250);
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(3);
const MAX_IMMEDIATE_TRANSITIONS: usize = 4;
const RESTART_THRESHOLD_SECS: f64 = 3.0;

// Platforms without system media controls discard monitor snapshots.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct PlaybackSnapshot {
    pub playback: Playback,
    pub library: Arc<Library>,
    pub library_revision: u64,
    pub timeline_revision: u64,
}

pub enum MonitorEvent {
    #[cfg(target_os = "macos")]
    Command(Command),
    Shutdown,
}

pub struct PlaybackMonitor {
    stop: mpsc::Sender<MonitorEvent>,
    worker: Option<JoinHandle<()>>,
}

impl PlaybackMonitor {
    pub fn shutdown(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = self.stop.send(MonitorEvent::Shutdown);
            let _ = worker.join();
        }
    }
}

impl Drop for PlaybackMonitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub(super) enum PlaybackEvent {
    Observe,
    Command(Command),
    Publish(Library),
}

pub(super) struct Transport {
    listening: Option<ListenSession>,
    pending: Vec<ListenSession>,
    last_checkpoint: Option<Instant>,
    advance_error: Option<Playback>,
    deferred_end: Option<ResumeState>,
    pub(super) state_revision: u64,
    timeline_revision: u64,
    pub(super) up_next: Vec<QueuedTrack>,
    context: PlaybackContext,
    ab_loop: Option<TrackLoop>,
    sleep_timer: Option<SleepTimer>,
    resume: Option<ResumeState>,
    resume_dirty: bool,
    is_favorite: bool,
}

impl Transport {
    pub(super) fn new(library: &Library, shuffle: bool, resume: Option<ResumeState>) -> Self {
        let mut context = PlaybackContext::library(library);
        context.rebuild_order(shuffle, None);
        Self {
            listening: None,
            pending: Vec::new(),
            last_checkpoint: None,
            advance_error: None,
            deferred_end: None,
            state_revision: 0,
            timeline_revision: 0,
            up_next: Vec::new(),
            context,
            ab_loop: None,
            sleep_timer: None,
            resume,
            resume_dirty: false,
            is_favorite: false,
        }
    }

    fn timeline_changed(&mut self) {
        self.timeline_revision += 1;
        self.state_revision += 1;
    }

    fn capture_resume(&mut self, resume: ResumeState) {
        if self.resume.as_ref().is_some_and(|saved| {
            saved.source_key == resume.source_key && saved.position_secs == resume.position_secs
        }) {
            return;
        }
        self.resume = Some(resume);
        self.resume_dirty = true;
    }

    pub(super) fn discard_history(&mut self, id: Option<&str>) {
        let matches = |listen: &ListenSession| id.is_none_or(|id| listen.id.to_string() == id);
        self.pending.retain(|listen| !matches(listen));
        if let Some(listen) = self.listening.as_mut().filter(|listen| matches(listen)) {
            listen.id = Uuid::new_v4();
            listen.started_at = now_unix();
            listen.listened_secs = 0.0;
            listen.checkpointed_ms = 0;
        }
    }

    fn clear_ab_loop(&mut self) {
        if self.ab_loop.take().is_some() {
            self.state_revision += 1;
        }
    }

    fn sleep_timer_due(&self, now: Instant) -> bool {
        self.sleep_timer
            .as_ref()
            .and_then(|timer| timer.deadline)
            .is_some_and(|deadline| now >= deadline)
    }

    fn clear_sleep_timer(&mut self) {
        if self.sleep_timer.take().is_some() {
            self.state_revision += 1;
        }
    }
}

pub(super) struct QueuedTrack {
    pub(super) item_id: String,
    pub(super) source_key: String,
    pub(super) track_id: String,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct ContextCursor {
    index: Option<usize>,
    queued: bool,
}

pub(super) struct PlaybackContext {
    kind: PlaybackContextKind,
    id: Option<String>,
    name: String,
    base_tracks: Vec<String>,
    play_order: Vec<String>,
    base_indices: Vec<usize>,
    cursor: ContextCursor,
    history_stack: Vec<String>,
    history_cursors: Vec<ContextCursor>,
}

impl PlaybackContext {
    pub(super) fn new(
        kind: PlaybackContextKind,
        id: Option<String>,
        name: String,
        tracks: Vec<String>,
    ) -> Self {
        let base_indices = (0..tracks.len()).collect();
        Self {
            kind,
            id,
            name,
            play_order: tracks.clone(),
            base_tracks: tracks,
            base_indices,
            cursor: ContextCursor::default(),
            history_stack: Vec::new(),
            history_cursors: Vec::new(),
        }
    }

    fn library(library: &Library) -> Self {
        Self::new(
            PlaybackContextKind::Library,
            None,
            "Library".into(),
            library
                .tracks
                .iter()
                .map(|track| track.id.clone())
                .collect(),
        )
    }

    fn rebuild_order(&mut self, shuffled: bool, previous_base: Option<&[String]>) {
        let occurrence_keys = |tracks: &[String]| {
            let mut counts = std::collections::HashMap::new();
            tracks
                .iter()
                .map(|id| {
                    let count = counts.entry(id).or_insert(0);
                    let key = (id.clone(), *count);
                    *count += 1;
                    key
                })
                .collect::<Vec<_>>()
        };
        let changed_indices = previous_base.map(|previous| {
            let by_occurrence: std::collections::HashMap<_, _> = occurrence_keys(&self.base_tracks)
                .into_iter()
                .enumerate()
                .map(|(index, key)| (key, index))
                .collect();
            occurrence_keys(previous)
                .into_iter()
                .map(|key| by_occurrence.get(&key).copied())
                .collect::<Vec<_>>()
        });
        let to_base = |cursor: ContextCursor| {
            let base = *self.base_indices.get(cursor.index?)?;
            match &changed_indices {
                Some(indices) => indices[base],
                None => Some(base),
            }
        };
        let anchor = to_base(self.cursor);
        let mut indices: Vec<_> = (0..self.base_tracks.len()).collect();
        if shuffled {
            // Hash occurrence indexes too, so duplicate playlist entries shuffle independently.
            indices.sort_by_cached_key(|&index| {
                let mut hash = Sha256::new();
                hash.update(self.base_tracks[index].as_bytes());
                hash.update(index.to_le_bytes());
                (Some(index) != anchor, hash.finalize())
            });
        }
        let mut by_base_index = vec![0; indices.len()];
        for (index, &base) in indices.iter().enumerate() {
            by_base_index[base] = index;
        }
        for cursor in std::iter::once(&mut self.cursor).chain(&mut self.history_cursors) {
            cursor.index = to_base(*cursor).map(|base| by_base_index[base]);
        }
        self.play_order = indices
            .iter()
            .map(|&base| self.base_tracks[base].clone())
            .collect();
        self.base_indices = indices;
    }

    fn remember(&mut self, id: String) {
        self.history_stack.push(id);
        self.history_cursors.push(self.cursor);
    }

    fn forget_latest(&mut self) {
        self.history_stack.pop();
        self.history_cursors.pop();
    }

    fn clear_position(&mut self) {
        self.cursor = ContextCursor::default();
        self.history_stack.clear();
        self.history_cursors.clear();
    }

    fn next_index(&self, repeat: RepeatMode) -> Option<usize> {
        let index = self.cursor.index.map_or(0, |i| i + 1);
        if index < self.play_order.len() {
            Some(index)
        } else if repeat == RepeatMode::All && !self.play_order.is_empty() {
            Some(0)
        } else {
            None
        }
    }

    fn previous_history_index(&self, library: &Library, shuffle: bool) -> Option<usize> {
        let follows_history = self.cursor.queued
            || shuffle
            || self
                .history_cursors
                .last()
                .is_some_and(|cursor| cursor.queued);
        if follows_history {
            self.history_stack
                .iter()
                .rposition(|id| find_track(library, id).is_ok())
        } else {
            None
        }
    }

    fn previous_index(&self, repeat: RepeatMode) -> Option<usize> {
        self.cursor
            .index
            .and_then(|i| i.checked_sub(1))
            .or_else(|| {
                (repeat == RepeatMode::All)
                    .then(|| self.play_order.len().checked_sub(1))
                    .flatten()
            })
    }
}

struct TrackLoop {
    source_key: String,
    points: AbLoop,
}

struct NavigationError {
    track_id: String,
    error: String,
}

struct SleepTimer {
    deadline: Option<Instant>,
    after_current_track: bool,
}

struct Sample {
    playback: Playback,
    finished: Option<ResumeState>,
}

impl Sample {
    fn current_id(&self) -> Option<&str> {
        self.finished
            .as_ref()
            .map(|state| state.track_id.as_str())
            .or(self.playback.track_id.as_deref())
    }
}

struct ListenSession {
    id: Uuid,
    source_key: String,
    track: Track,
    started_at: u64,
    position: f64,
    playing: bool,
    listened_secs: f64,
    checkpointed_ms: u64,
}

impl ListenSession {
    fn new(source_key: String, track: Track, started_at: u64) -> Self {
        Self {
            id: Uuid::new_v4(),
            source_key,
            track,
            started_at,
            position: 0.0,
            playing: true,
            listened_secs: 0.0,
            checkpointed_ms: 0,
        }
    }

    fn observe_position(&mut self, position: f64, after_seek: bool, speed: f64) {
        if !position.is_finite() || position < 0.0 {
            return;
        }
        if self.playing && !after_seek && position > self.position {
            self.listened_secs += (position - self.position) / speed.clamp(0.5, 2.0);
        }
        self.position = position;
    }

    fn resume_state(&self) -> ResumeState {
        ResumeState {
            source_key: self.source_key.clone(),
            track_id: self.track.id.clone(),
            position_secs: self.position,
            updated_at: now_unix(),
        }
    }

    fn listened_ms(&self) -> u64 {
        (self.listened_secs * 1000.0).floor() as u64
    }

    fn checkpoint(&mut self, history: &dyn ListeningStore) -> Result<(), String> {
        let listened_ms = self.listened_ms();
        if listened_ms > self.checkpointed_ms {
            history.checkpoint(
                &self.id.to_string(),
                &self.source_key,
                &self.track,
                self.started_at,
                listened_ms,
            )?;
            self.checkpointed_ms = listened_ms;
        }
        Ok(())
    }
}

pub(super) fn source_prefix(library: &Library, root: &Path) -> String {
    if library.drive.is_some() {
        "drive:".into()
    } else {
        let root_key = hex::encode(Sha256::digest(root.as_os_str().as_encoded_bytes()));
        format!("local:{root_key}/")
    }
}

pub(super) fn track_source_key(prefix: &str, id: &str) -> String {
    if prefix == "drive:" {
        // Drive track IDs already contain the account and file keys.
        format!("{prefix}{}", id.replace('\\', "/"))
    } else {
        format!("{prefix}{id}")
    }
}

fn source_key(library: &Library, root: &Path, track: &Track) -> String {
    track_source_key(&source_prefix(library, root), &track.id)
}

pub(super) fn find_track<'a>(library: &'a Library, id: &str) -> Result<&'a Track, String> {
    library
        .tracks
        .iter()
        .find(|track| track.id == id)
        .ok_or_else(|| "Трек отсутствует в выбранной медиатеке.".into())
}

fn resume_track<'a>(library: &'a Library, resume: &ResumeState) -> Option<&'a Track> {
    let prefix = source_prefix(library, library.folder.as_deref()?);
    if !resume.source_key.starts_with(&prefix) {
        return None;
    }
    let matches = |track: &&Track| track_source_key(&prefix, &track.id) == resume.source_key;
    find_track(library, &resume.track_id)
        .ok()
        .filter(matches)
        .or_else(|| library.tracks.iter().find(matches))
}

impl Session {
    fn compose_playback(&self, mut state: Playback, now: Instant) -> Playback {
        let transport = &self.transport;
        let settings = &self.audio_settings;
        let context = &transport.context;
        let current = state.track_id.is_some();
        state.volume = settings.volume;
        state.muted = settings.muted;
        state.speed = settings.speed;
        state.repeat_mode = settings.repeat_mode;
        state.shuffle = settings.shuffle;
        state.ab_loop = transport
            .ab_loop
            .as_ref()
            .map(|looped| looped.points.clone());
        state.sleep_timer = transport.sleep_timer.as_ref().map(|timer| SleepTimerState {
            remaining_secs: timer.deadline.map(|deadline| {
                let remaining = deadline.saturating_duration_since(now);
                remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)
            }),
            after_current_track: timer.after_current_track,
        });
        state.queue_len = transport.up_next.len();
        let keys = self
            .library
            .folder
            .as_deref()
            .map(|root| source_prefix(&self.library, root));
        state.can_next = (current && context.next_index(settings.repeat_mode).is_some())
            || keys.is_some_and(|prefix| {
                transport.up_next.iter().any(|item| {
                    item.source_key == track_source_key(&prefix, &item.track_id)
                        && find_track(&self.library, &item.track_id).is_ok()
                })
            });
        state.can_previous = current
            && (self.can_restart_track(&state)
                || context
                    .previous_history_index(&self.library, settings.shuffle)
                    .is_some()
                || context.previous_index(settings.repeat_mode).is_some());
        state.context_name = current.then(|| context.name.clone());
        state.is_favorite = current && transport.is_favorite;
        if let Some(resume) = &transport.resume {
            if let Some(track) = resume_track(&self.library, resume) {
                state.last_track_id = Some(track.id.clone());
                state.last_position_secs = Some(resume.position_secs);
            }
        }
        state.state_revision = transport.state_revision;
        state
    }

    pub(super) fn refresh_current_favorite(&mut self, source_key: &str, favorite: bool) {
        let transport = &mut self.transport;
        if transport.is_favorite != favorite
            && transport
                .listening
                .as_ref()
                .is_some_and(|listen| listen.source_key == source_key)
        {
            transport.is_favorite = favorite;
            transport.state_revision += 1;
        }
    }

    fn can_restart_track(&self, state: &Playback) -> bool {
        state.position_secs > RESTART_THRESHOLD_SECS
            && self
                .transport
                .listening
                .as_ref()
                .and_then(|listen| listen.track.duration_secs)
                .is_some_and(|duration| duration > 0.0)
    }

    pub(super) fn queue_state(&self) -> QueueState {
        let context = &self.transport.context;
        let prefix = self
            .library
            .folder
            .as_deref()
            .map(|root| source_prefix(&self.library, root));
        QueueState {
            revision: self.transport.state_revision,
            up_next: self
                .transport
                .up_next
                .iter()
                .map(|item| {
                    let track = prefix
                        .as_ref()
                        .filter(|prefix| {
                            item.source_key == track_source_key(prefix, &item.track_id)
                        })
                        .and_then(|_| find_track(&self.library, &item.track_id).ok())
                        .cloned();
                    QueueItem {
                        item_id: item.item_id.clone(),
                        source_key: item.source_key.clone(),
                        track_id: item.track_id.clone(),
                        available: track.is_some(),
                        track,
                    }
                })
                .collect(),
            context: PlaybackContextInfo {
                kind: context.kind,
                id: context.id.clone(),
                name: context.name.clone(),
                total_tracks: context.play_order.len(),
            },
            context_tracks: context.play_order.clone(),
            current_index: if context.cursor.queued {
                None
            } else {
                context.cursor.index
            },
            next_context_index: (context.cursor.index.is_some()
                || context.cursor.queued
                || !self.transport.up_next.is_empty())
            .then(|| context.next_index(self.audio_settings.repeat_mode))
            .flatten(),
        }
    }

    pub(super) fn validate_queue_revision(&self, expected: Option<u64>) -> Result<(), String> {
        let revision = self.transport.state_revision;
        if let Some(expected) = expected.filter(|expected| *expected != revision) {
            return Err(format!(
                "Stale queue revision: expected {expected}, current {revision}."
            ));
        }
        Ok(())
    }

    fn finish_listening(&mut self) {
        if let Some(listen) = self.transport.listening.take() {
            if listen.listened_ms() > listen.checkpointed_ms {
                self.transport.pending.push(listen);
            }
        }
    }

    fn sample_playback(&mut self, after_seek: bool, honor_loop: bool) -> Sample {
        let mut playback = self.audio.state();
        let finished = self.audio.take_finished();
        let mut ended = self.transport.deferred_end.take();
        let speed = self.audio_settings.speed;
        if let Some(listen) = &mut self.transport.listening {
            if let Some((_, position)) = finished.filter(|(id, _)| *id == listen.track.id) {
                let loop_end = self
                    .transport
                    .ab_loop
                    .as_ref()
                    .filter(|looped| looped.source_key == listen.source_key)
                    .and_then(|looped| looped.points.end_secs);
                let position = if honor_loop {
                    loop_end.map_or(position, |end| position.min(end))
                } else {
                    position
                };
                listen.observe_position(position, after_seek, speed);
                ended = Some(listen.resume_state());
                if loop_end.is_some() {
                    listen.playing = false;
                } else {
                    self.finish_listening();
                }
                playback = Playback::default();
            } else if playback.track_id.as_deref() == Some(&listen.track.id)
                && matches!(playback.phase, Phase::Playing | Phase::Paused)
            {
                let position = if honor_loop && playback.phase == Phase::Playing {
                    self.transport
                        .ab_loop
                        .as_ref()
                        .and_then(|ab| ab.points.end_secs)
                        .map_or(playback.position_secs, |end| {
                            playback.position_secs.min(end)
                        })
                } else {
                    playback.position_secs
                };
                listen.observe_position(position, after_seek, speed);
                listen.playing = playback.phase == Phase::Playing;
            } else if ended.is_none() {
                self.finish_listening();
            }
        }
        if !matches!(playback.phase, Phase::Playing | Phase::Paused) {
            self.playing_root = None;
        }
        let playback = self.transport.advance_error.clone().unwrap_or(playback);
        Sample {
            playback,
            finished: ended,
        }
    }

    fn stop_playback(&mut self, before: Sample) -> Result<Sample, String> {
        if let Some(resume) = before.finished.or_else(|| {
            self.transport
                .listening
                .as_ref()
                .map(ListenSession::resume_state)
        }) {
            self.transport.capture_resume(resume);
        }
        self.audio.stop()?;
        if before.playback.track_id.is_some()
            || self.transport.context.cursor.index.is_some()
            || self.transport.context.cursor.queued
        {
            self.transport.timeline_changed();
        }
        self.finish_listening();
        self.transport.context.clear_position();
        self.transport.clear_ab_loop();
        self.transport.advance_error = None;
        self.transport.is_favorite = false;
        Ok(self.sample_playback(false, false))
    }
}

impl Service {
    pub fn start_playback_monitor<F>(
        self: &Arc<Self>,
        connect: impl FnOnce(mpsc::Sender<MonitorEvent>) -> F + Send + 'static,
    ) -> Result<PlaybackMonitor, String>
    where
        F: FnMut(PlaybackSnapshot),
    {
        let (stop, signal) = mpsc::channel();
        let service = Arc::clone(self);
        let commands = stop.clone();
        let worker = thread::Builder::new()
            .name("feoms-playback".into())
            .spawn(move || {
                let mut publish = connect(commands);
                loop {
                    let event = signal.recv_timeout(OBSERVE_INTERVAL);
                    if matches!(
                        event,
                        Ok(MonitorEvent::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected)
                    ) {
                        break;
                    }
                    #[cfg(target_os = "macos")]
                    if let Ok(MonitorEvent::Command(command)) = event {
                        if let Err(error) = service.execute(command) {
                            eprintln!("Не удалось выполнить медиакоманду: {error}");
                        }
                    }
                    if let Some(snapshot) = service.observe_playback(Instant::now()) {
                        publish(snapshot);
                    }
                }
                service.shutdown_playback();
            })
            .map_err(|error| format!("Не удалось запустить наблюдение за плеером: {error}"))?;
        Ok(PlaybackMonitor {
            stop,
            worker: Some(worker),
        })
    }

    fn observe_playback(&self, now: Instant) -> Option<PlaybackSnapshot> {
        let mut session = lock(&self.session).ok()?;
        let playback = self
            .reconcile_playback(&mut session, PlaybackEvent::Observe, now)
            .ok()?;
        Some(PlaybackSnapshot {
            playback,
            library: Arc::clone(&session.library),
            library_revision: session.revision,
            timeline_revision: session.transport.timeline_revision,
        })
    }

    fn shutdown_playback(&self) {
        if let Ok(mut session) = lock(&self.session) {
            let now = Instant::now();
            let _ =
                self.reconcile_playback(&mut session, PlaybackEvent::Command(Command::Stop), now);
            if let Some(error) = self.checkpoint_playback(&mut session, now, true) {
                eprintln!("Не удалось сохранить историю прослушивания: {error}");
            }
        }
    }

    pub(super) fn playback_command(&self, command: Command) -> Result<Reply, String> {
        let mut session = lock(&self.session)?;
        let settings = matches!(
            command,
            Command::GetAudioSettings
                | Command::SetReplayGain { .. }
                | Command::SetEqualizer { .. }
        );
        let event = if matches!(command, Command::State) {
            PlaybackEvent::Observe
        } else {
            PlaybackEvent::Command(command)
        };
        let state = self.reconcile_playback(&mut session, event, Instant::now())?;
        Ok(if settings {
            Reply::AudioSettings(session.audio_settings.clone())
        } else {
            Reply::Playback(state)
        })
    }

    pub(super) fn reconcile_playback(
        &self,
        session: &mut Session,
        event: PlaybackEvent,
        now: Instant,
    ) -> Result<Playback, String> {
        let explicit = matches!(
            &event,
            PlaybackEvent::Command(
                Command::Play { .. }
                    | Command::PlayContext { .. }
                    | Command::PlayPlaylist { .. }
                    | Command::PlayLibraryQuery { .. }
                    | Command::QueuePlayItem { .. }
                    | Command::QueuePlayContextIndex { .. }
                    | Command::Stop
                    | Command::Next
                    | Command::Previous
                    | Command::Seek { .. }
                    | Command::ResumeLastPlayback
            )
        );
        let timer_expired = session.transport.sleep_timer_due(now);
        let had_session = session.transport.listening.is_some();
        let pending_before = session.transport.pending.len();
        let mut checkpoint = !matches!(event, PlaybackEvent::Observe);
        let before = session.sample_playback(false, !explicit && !timer_expired);
        let pending_end = before.finished.clone();
        let previous_revision = session.transport.state_revision;
        let handled = match event {
            PlaybackEvent::Observe => Ok(before),
            PlaybackEvent::Command(command) => {
                self.apply_playback_command(session, command, before, now)
            }
            PlaybackEvent::Publish(library) => {
                Ok(self.replace_playback_library(session, library, before))
            }
        };
        if handled.is_err() && session.transport.state_revision == previous_revision {
            // A rejected command must not swallow an EOF already consumed from the backend.
            session.transport.deferred_end = pending_end;
        }
        let result = handled.and_then(|mut sample| {
            if !explicit && session.transport.sleep_timer_due(now) {
                let after_current_track = session
                    .transport
                    .sleep_timer
                    .as_ref()
                    .is_some_and(|timer| timer.after_current_track);
                session.transport.clear_sleep_timer();
                checkpoint = true;
                if after_current_track || sample.finished.is_some() {
                    return session.stop_playback(sample);
                }
                if sample.playback.phase == Phase::Playing {
                    sample = self.pause_playback(session, sample)?;
                    if sample.finished.is_some() {
                        return session.stop_playback(sample);
                    }
                }
                return Ok(sample);
            }
            if !explicit && sample.playback.phase == Phase::Playing {
                let loop_start = session.transport.ab_loop.as_ref().and_then(|ab| {
                    ab.points
                        .end_secs
                        .filter(|end| sample.playback.position_secs >= *end)
                        .map(|_| ab.points.start_secs)
                });
                if let Some(start) = loop_start {
                    // The pre-seek sample records progress up to B. The post-seek
                    // sample establishes the new baseline without adding the jump.
                    match self.seek(session, start) {
                        Ok(after) => sample = after,
                        Err(error) => {
                            // Playback can finish while the backend is trying to seek.
                            sample = session.sample_playback(false, true);
                            if sample.finished.is_none() {
                                session.transport.clear_ab_loop();
                                return Err(error);
                            }
                        }
                    }
                }
            }
            Ok(self.handle_natural_end(session, sample, !explicit))
        });
        checkpoint |= session.transport.pending.len() > pending_before
            || had_session && session.transport.listening.is_none()
            || session.transport.resume_dirty && timer_expired;
        self.checkpoint_playback(session, now, checkpoint);
        result.map(|sample| session.compose_playback(sample.playback, now))
    }

    fn replace_playback_library(
        &self,
        session: &mut Session,
        library: Library,
        mut before: Sample,
    ) -> Sample {
        let old = &session.library;
        let same_source = match (&old.drive, &library.drive) {
            (Some(a), Some(b)) => a.id == b.id,
            (None, None) => old.folder == library.folder,
            _ => false,
        };
        if !same_source
            || before
                .current_id()
                .is_some_and(|id| !self.can_keep_playing(old, &library, id))
        {
            // The index is already persisted. Publish it even if the backend reports
            // an error while stopping the previous source.
            before = session.stop_playback(before).unwrap_or_else(|_| {
                session.finish_listening();
                session.transport.advance_error = None;
                session.transport.clear_ab_loop();
                session.transport.is_favorite = false;
                session.transport.context.clear_position();
                Sample {
                    playback: Playback::default(),
                    finished: None,
                }
            });
        }
        let context = &mut session.transport.context;
        let old_tracks = context.base_tracks.clone();
        if !same_source {
            session.transport.up_next.clear();
            *context = PlaybackContext::library(&library);
        } else if context.kind == PlaybackContextKind::Library {
            context.base_tracks = library
                .tracks
                .iter()
                .map(|track| track.id.clone())
                .collect();
        } else {
            let ids: HashSet<_> = library
                .tracks
                .iter()
                .map(|track| track.id.as_str())
                .collect();
            context.base_tracks.retain(|id| ids.contains(id.as_str()));
        }
        if !same_source {
            context.rebuild_order(session.audio_settings.shuffle, None);
        } else if old_tracks != context.base_tracks {
            context.rebuild_order(session.audio_settings.shuffle, Some(&old_tracks));
        }
        session.library = Arc::new(library);
        session.revision += 1;
        session.transport.state_revision += 1;
        before
    }

    fn apply_playback_command(
        &self,
        session: &mut Session,
        command: Command,
        before: Sample,
        now: Instant,
    ) -> Result<Sample, String> {
        let command = match command {
            Command::TogglePlayback if before.playback.phase == Phase::Playing => Command::Pause,
            Command::TogglePlayback => Command::Resume,
            other => other,
        };
        match command {
            Command::Play {
                id,
                expected_source_key,
            } => {
                if let Some(expected) = expected_source_key {
                    let (track, root) = Self::indexed_track(session, &id)?;
                    if source_key(&session.library, root, track) != expected {
                        return Err("Трек относится к другой медиатеке.".into());
                    }
                }
                let context = PlaybackContext::library(&session.library);
                self.start_context(session, context, Some(&id))
            }
            Command::QueuePlayItem {
                item_id,
                expected_revision,
            } => {
                session.validate_queue_revision(expected_revision)?;
                let index = session
                    .transport
                    .up_next
                    .iter()
                    .position(|item| item.item_id == item_id)
                    .ok_or("Трек очереди не найден.")?;
                let item = &session.transport.up_next[index];
                let (track, root) = Self::indexed_track(session, &item.track_id)?;
                if source_key(&session.library, root, track) != item.source_key {
                    return Err("Трек относится к другой медиатеке.".into());
                }
                let path = self.collection.resolve(root, &track.id)?;
                let sample =
                    self.start_resolved_track(session, track.clone(), root.to_path_buf(), path)?;
                session.transport.up_next.remove(index);
                let context = &mut session.transport.context;
                if let Some(id) = before.current_id() {
                    context.remember(id.into());
                }
                context.cursor.queued = true;
                Ok(sample)
            }
            Command::QueuePlayContextIndex {
                index,
                expected_revision,
            } => {
                session.validate_queue_revision(expected_revision)?;
                let id = session
                    .transport
                    .context
                    .play_order
                    .get(index)
                    .ok_or("Позиция трека за пределами очереди.")?
                    .clone();
                let sample = self.start_track(session, &id)?;
                let context = &mut session.transport.context;
                if let Some(id) = before.current_id() {
                    context.remember(id.into());
                }
                context.cursor = ContextCursor {
                    index: Some(index),
                    queued: false,
                };
                Ok(sample)
            }
            Command::PlayPlaylist {
                playlist_id,
                start_track_id,
                start_item_id,
            } => {
                let (context, index) =
                    self.playlist_context(&session.library, playlist_id, start_item_id.as_deref())?;
                self.start_context_at(session, context, start_track_id.as_deref(), index)
            }
            Command::PlayLibraryQuery {
                query,
                artist,
                album,
                genre,
                codec,
                lossless_only,
                hi_res_only,
                favorites_only,
                sort_by,
                sort_dir,
                start_track_id,
                name,
            } => {
                let context = self.library_query_context(
                    &session.library,
                    LibraryFilter {
                        text: query,
                        artist,
                        album,
                        genre,
                        codec,
                        lossless_only,
                        hi_res_only,
                        favorites_only,
                        sort_by,
                        sort_dir,
                    },
                    name,
                )?;
                self.start_context(session, context, start_track_id.as_deref())
            }
            Command::PlayContext {
                kind,
                id,
                name,
                track_ids,
                start_track_id,
            } => {
                let context = self.resolve_context(&session.library, kind, id, name, track_ids)?;
                self.start_context(session, context, start_track_id.as_deref())
            }
            Command::ResumeLastPlayback => self.resume_saved_playback(session),
            Command::Stop => session.stop_playback(before),
            Command::Next => self
                .next_track(session, before)
                .map_err(|failure| failure.error),
            Command::Previous => self.previous_track(session, before),
            Command::Seek { position_secs } => {
                validate_position(position_secs)?;
                if before.finished.is_some() {
                    session.stop_playback(before)?;
                    return Err("Воспроизведение завершилось до перемотки.".into());
                }
                self.seek(session, position_secs)
            }
            Command::Pause => {
                let mut after = self.pause_playback(session, before)?;
                if after.finished.is_some() {
                    after = session.stop_playback(after)?;
                }
                Ok(after)
            }
            Command::Resume => {
                session.audio.resume()?;
                session.transport.deferred_end = before.finished;
                let after = session.sample_playback(false, false);
                if after.playback.phase != before.playback.phase {
                    session.transport.timeline_changed();
                }
                Ok(after)
            }
            Command::GetAudioSettings => Ok(before),
            Command::SetVolume { .. }
            | Command::SetMuted { .. }
            | Command::SetPlaybackSpeed { .. }
            | Command::SetRepeatMode { .. }
            | Command::SetShuffle { .. }
            | Command::SetReplayGain { .. }
            | Command::SetEqualizer { .. } => {
                self.set_audio_settings(session, command)?;
                Ok(before)
            }
            Command::SetAbLoop {
                start_secs,
                end_secs,
            } => {
                let listen = session
                    .transport
                    .listening
                    .as_ref()
                    .ok_or("Для повтора A–B включите трек.")?;
                let start = start_secs
                    .or_else(|| {
                        session
                            .transport
                            .ab_loop
                            .as_ref()
                            .map(|looped| looped.points.start_secs)
                    })
                    .ok_or("Укажите начало повтора A–B.")?;
                validate_position(start)?;
                let duration = listen
                    .track
                    .duration_secs
                    .filter(|duration| *duration > 0.0);
                if duration.is_some_and(|duration| start >= duration) {
                    return Err("Начало повтора A–B за пределами трека.".into());
                }
                if let Some(end) = end_secs {
                    validate_position(end)?;
                    if end <= start + 0.1 || duration.is_none_or(|duration| end > duration) {
                        return Err(
                            "Конец повтора A–B должен быть после начала и в пределах трека.".into(),
                        );
                    }
                }
                session.transport.ab_loop = Some(TrackLoop {
                    source_key: listen.source_key.clone(),
                    points: AbLoop {
                        start_secs: start,
                        end_secs,
                    },
                });
                session.transport.state_revision += 1;
                Ok(before)
            }
            Command::ClearAbLoop => {
                session.transport.clear_ab_loop();
                Ok(before)
            }
            Command::SetSleepTimer {
                minutes,
                after_current_track,
            } => {
                if minutes.is_some() && after_current_track {
                    return Err(
                        "Выберите либо таймер в минутах, либо остановку после текущего трека."
                            .into(),
                    );
                }
                if minutes.is_some_and(|minutes| !(1..=1440).contains(&minutes))
                    || minutes.is_none() && !after_current_track
                {
                    return Err(
                        "Укажите от 1 до 1440 минут или остановку после текущего трека.".into(),
                    );
                }
                session.transport.sleep_timer = Some(SleepTimer {
                    deadline: minutes
                        .map(|minutes| now + Duration::from_secs(u64::from(minutes) * 60)),
                    after_current_track,
                });
                session.transport.state_revision += 1;
                Ok(before)
            }
            Command::CancelSleepTimer => {
                session.transport.clear_sleep_timer();
                Ok(before)
            }
            _ => unreachable!("playback command"),
        }
    }

    fn pause_playback(&self, session: &mut Session, before: Sample) -> Result<Sample, String> {
        session.audio.pause()?;
        let mut after = session.sample_playback(false, false);
        after.finished = after.finished.or(before.finished);
        if after.playback.phase != before.playback.phase {
            session.transport.timeline_changed();
        }
        if let Some(resume) = session
            .transport
            .listening
            .as_ref()
            .map(ListenSession::resume_state)
        {
            session.transport.capture_resume(resume);
        }
        Ok(after)
    }

    fn set_audio_settings(&self, session: &mut Session, command: Command) -> Result<(), String> {
        let previous = &session.audio_settings;
        let mut settings = previous.clone();
        match &command {
            Command::SetVolume { volume } => {
                if !volume.is_finite() || !(0.0..=1.0).contains(volume) {
                    return Err("Громкость должна быть числом от 0 до 1.".into());
                }
                settings.volume = *volume;
            }
            Command::SetMuted { muted } => settings.muted = *muted,
            Command::SetPlaybackSpeed { speed } => {
                if !speed.is_finite() || !(0.5..=2.0).contains(speed) {
                    return Err("Скорость должна быть числом от 0.5 до 2.".into());
                }
                settings.speed = *speed;
            }
            Command::SetRepeatMode { mode } => settings.repeat_mode = *mode,
            Command::SetShuffle { enabled } => settings.shuffle = *enabled,
            Command::SetReplayGain { mode } => settings.replay_gain = *mode,
            Command::SetEqualizer {
                enabled,
                preset,
                bands,
            } => {
                let bands = match (preset.as_str(), bands) {
                    (_, Some(bands)) if bands.iter().all(|band| band.is_finite()) => *bands,
                    (_, Some(_)) => {
                        return Err("Значения эквалайзера должны быть конечными.".into())
                    }
                    ("custom", None) => settings.equalizer.bands,
                    (preset, None) => EqualizerSettings::preset_bands(preset)
                        .ok_or("Неизвестный профиль эквалайзера.")?,
                };
                settings.equalizer = EqualizerSettings {
                    enabled: *enabled,
                    preset: preset.clone(),
                    bands,
                }
                .sanitized();
            }
            _ => unreachable!("audio setting command"),
        }
        if settings == *previous {
            // A previous backend rollback may have failed. Save the applied value on retry.
            return self.user_data.save_audio_settings(&settings);
        }
        let track = session
            .transport
            .listening
            .as_ref()
            .map(|listen| &listen.track);
        let apply = |audio: &mut dyn super::ports::Audio, settings: &AudioSettings| match command {
            Command::SetVolume { .. } => audio.set_volume(settings.volume),
            Command::SetMuted { .. } => audio.set_muted(settings.muted),
            Command::SetPlaybackSpeed { .. } => audio.set_speed(settings.speed),
            Command::SetReplayGain { .. } | Command::SetEqualizer { .. } => audio.set_audio_dsp(
                replay_gain(track, settings.replay_gain),
                &settings.equalizer,
            ),
            _ => Ok(()),
        };
        apply(session.audio.as_mut(), &settings)?;
        let write = self.user_data.save_audio_settings(&settings);
        let result = match write {
            Ok(()) => Ok(()),
            Err(error) => match apply(session.audio.as_mut(), previous) {
                Ok(()) => return Err(error),
                Err(restore_error) => Err(format!(
                    "{error}. Не удалось восстановить аудионастройку: {restore_error}"
                )),
            },
        };
        if settings.shuffle != previous.shuffle {
            session
                .transport
                .context
                .rebuild_order(settings.shuffle, None);
        }
        if settings.speed != previous.speed {
            session.transport.timeline_changed();
        } else {
            session.transport.state_revision += 1;
        }
        session.audio_settings = settings;
        result
    }

    fn seek(&self, session: &mut Session, position: f64) -> Result<Sample, String> {
        let duration = session
            .transport
            .listening
            .as_ref()
            .and_then(|listen| listen.track.duration_secs);
        // The displayed end can round to a neighboring float in JSON. Seek inside it.
        let target = duration
            .filter(|end| {
                end.is_finite() && *end > 0.0 && (end - position).abs() <= 2.0 * f64::EPSILON * end
            })
            .map_or(position, |end| (end - 0.001).max(0.0));
        session.audio.seek(target)?;
        session.transport.timeline_changed();
        Ok(session.sample_playback(true, false))
    }

    fn resume_saved_playback(&self, session: &mut Session) -> Result<Sample, String> {
        let saved_resume = session
            .transport
            .resume
            .clone()
            .ok_or("Нет сохранённой позиции.")?;
        let track = resume_track(&session.library, &saved_resume)
            .ok_or("Сохранённый трек отсутствует в этой медиатеке.")?;
        let id = track.id.clone();
        let position = track
            .duration_secs
            .filter(|end| end.is_finite() && *end > 0.0)
            .map_or(saved_resume.position_secs, |end| {
                saved_resume
                    .position_secs
                    .clamp(0.0, (end - 0.001).max(0.0))
            });
        let mut context = PlaybackContext::library(&session.library);
        let position_in_base = context
            .base_tracks
            .iter()
            .position(|track| track == &id)
            .ok_or("Трек отсутствует в выбранной очереди.")?;
        context.cursor.index = Some(position_in_base);
        context.rebuild_order(session.audio_settings.shuffle, None);
        let index = context.cursor.index.unwrap_or(0);
        let track_id = context
            .play_order
            .get(index)
            .ok_or("В выбранной очереди нет доступных треков.")?
            .clone();
        let sample = self.start_track(session, &track_id)?;
        let sample = if sample.finished.is_none() && position > 0.0 {
            self.seek(session, position).inspect_err(|_| {
                let _ = session.audio.stop();
                session.playing_root = None;
                session.transport.listening = None;
                session.transport.resume = Some(saved_resume);
            })?
        } else {
            sample
        };
        context.cursor.index = Some(index);
        session.transport.context = context;
        session.transport.state_revision += 1;
        Ok(sample)
    }

    fn start_context(
        &self,
        session: &mut Session,
        context: PlaybackContext,
        id: Option<&str>,
    ) -> Result<Sample, String> {
        self.start_context_at(session, context, id, None)
    }

    fn start_context_at(
        &self,
        session: &mut Session,
        mut context: PlaybackContext,
        id: Option<&str>,
        index: Option<usize>,
    ) -> Result<Sample, String> {
        context.cursor.index = match (index, id) {
            (Some(index), _) => Some(index),
            (None, Some(id)) => Some(
                context
                    .base_tracks
                    .iter()
                    .position(|track| track == id)
                    .ok_or("Трек отсутствует в выбранной очереди.")?,
            ),
            (None, None) => None,
        };
        context.rebuild_order(session.audio_settings.shuffle, None);
        let index = context.cursor.index.unwrap_or(0);
        let track = context
            .play_order
            .get(index)
            .ok_or("В выбранной очереди нет доступных треков.")?;
        let sample = self.start_track(session, track)?;
        context.cursor.index = Some(index);
        session.transport.context = context;
        Ok(sample)
    }

    fn next_track(&self, session: &mut Session, before: Sample) -> Result<Sample, NavigationError> {
        let queue_len = session.transport.up_next.len();
        let mut queue = session.transport.up_next.drain(..);
        let queued = queue.find_map(|item| {
            let track = find_track(&session.library, &item.track_id).ok()?;
            let root = session.library.folder.as_deref()?;
            if source_key(&session.library, root, track) != item.source_key {
                return None;
            }
            let path = self.collection.resolve(root, &item.track_id).ok()?;
            Some((track.clone(), root.to_path_buf(), path))
        });
        let consumed = queue_len - queue.len();
        let remaining: Vec<_> = queue.collect();
        if consumed > 0 {
            session.transport.state_revision += 1;
        }
        session.transport.up_next = remaining;
        let current = before.current_id().map(str::to_owned);
        if let Some((track, root, path)) = queued {
            let track_id = track.id.clone();
            let result = self.start_resolved_track(session, track, root, path);
            if result.is_ok() || session.transport.listening.is_none() {
                if let Some(id) = current {
                    session.transport.context.remember(id);
                }
                session.transport.context.cursor.queued = true;
            }
            return result.map_err(|error| NavigationError { track_id, error });
        }
        if let Some(id) = current {
            if let Some(index) = session
                .transport
                .context
                .next_index(session.audio_settings.repeat_mode)
            {
                let track_id = session.transport.context.play_order[index].clone();
                let result = self.start_track(session, &track_id);
                if result.is_ok() || session.transport.listening.is_none() {
                    // Keep the attempted index after a decode failure so manual Next can continue.
                    let context = &mut session.transport.context;
                    context.remember(id);
                    context.cursor = ContextCursor {
                        index: Some(index),
                        queued: false,
                    };
                    if result.is_err() {
                        session.transport.state_revision += 1;
                    }
                }
                return result.map_err(|error| NavigationError { track_id, error });
            }
            return session
                .stop_playback(before)
                .map_err(|error| NavigationError {
                    track_id: id,
                    error,
                });
        }
        Ok(before)
    }

    fn previous_track(&self, session: &mut Session, before: Sample) -> Result<Sample, String> {
        if session.can_restart_track(&before.playback) {
            return self.seek(session, 0.0);
        }
        if before.current_id().is_none() {
            return Ok(before);
        }
        let context = &mut session.transport.context;
        if let Some(index) =
            context.previous_history_index(&session.library, session.audio_settings.shuffle)
        {
            let id = context.history_stack[index].clone();
            let cursor = context.history_cursors[index];
            let sample = self.start_track(session, &id)?;
            let context = &mut session.transport.context;
            while context.history_stack.len() > index {
                context.forget_latest();
            }
            context.cursor = cursor;
            return Ok(sample);
        }
        if let Some(index) = context.previous_index(session.audio_settings.repeat_mode) {
            let id = context.play_order[index].clone();
            let sample = self.start_track(session, &id)?;
            let context = &mut session.transport.context;
            context.cursor = ContextCursor {
                index: Some(index),
                queued: false,
            };
            if context.history_cursors.last() == Some(&context.cursor) {
                context.forget_latest();
            }
            return Ok(sample);
        }
        if before.finished.is_some() {
            return session.stop_playback(before);
        }
        Ok(before)
    }

    fn start_track(&self, session: &mut Session, id: &str) -> Result<Sample, String> {
        let (track, root) = Self::indexed_track(session, id)?;
        let path = self.collection.resolve(root, id)?;
        self.start_resolved_track(session, track.clone(), root.to_path_buf(), path)
    }

    fn indexed_track<'a>(session: &'a Session, id: &str) -> Result<(&'a Track, &'a Path), String> {
        let track = find_track(&session.library, id)?;
        let root = session
            .library
            .folder
            .as_deref()
            .ok_or("Выберите папку с музыкой.")?;
        Ok((track, root))
    }

    fn start_resolved_track(
        &self,
        session: &mut Session,
        track: Track,
        root: PathBuf,
        path: PathBuf,
    ) -> Result<Sample, String> {
        let settings = &session.audio_settings;
        let source = source_key(&session.library, &root, &track);
        let favorite = self.user_data.is_favorite(&source)?;
        let old_gain = replay_gain(
            session
                .transport
                .listening
                .as_ref()
                .map(|listen| &listen.track),
            settings.replay_gain,
        );
        session.audio.set_audio_dsp(
            replay_gain(Some(&track), settings.replay_gain),
            &settings.equalizer,
        )?;
        session.transport.advance_error = None;
        if let Err(error) = session.audio.play(&track.id, &path) {
            let _ = session.audio.set_audio_dsp(old_gain, &settings.equalizer);
            let sample = session.sample_playback(false, false);
            if session.transport.listening.is_none() && sample.playback.phase == Phase::Error {
                session.transport.clear_ab_loop();
                session.transport.timeline_changed();
            }
            return Err(error);
        }
        session.finish_listening();
        if session
            .transport
            .ab_loop
            .as_ref()
            .is_some_and(|looped| looped.source_key != source)
        {
            session.transport.clear_ab_loop();
        }
        session.transport.timeline_changed();
        session.transport.is_favorite = favorite;
        session.transport.listening = Some(ListenSession::new(source, track, now_unix()));
        session.playing_root = Some(root);
        Ok(session.sample_playback(false, false))
    }

    fn restart_ab_loop(
        &self,
        session: &mut Session,
        id: &str,
        start: f64,
    ) -> Result<Sample, String> {
        let (_, root) = Self::indexed_track(session, id)?;
        let path = self.collection.resolve(root, id)?;
        let root = root.to_path_buf();
        session.audio.play(id, &path)?;
        session.playing_root = Some(root);
        session.transport.timeline_changed();
        let sample = session.sample_playback(true, true);
        if sample.finished.is_some() || start == 0.0 {
            return Ok(sample);
        }
        self.seek(session, start).inspect_err(|_| {
            let _ = session.audio.stop();
            session.playing_root = None;
            session.finish_listening();
        })
    }

    fn handle_natural_end(
        &self,
        session: &mut Session,
        mut sample: Sample,
        honor_loop: bool,
    ) -> Sample {
        let mut repeated = false;
        for _ in 0..MAX_IMMEDIATE_TRANSITIONS {
            let Some(finished) = &sample.finished else {
                return sample;
            };
            let id = finished.track_id.clone();
            if session
                .transport
                .sleep_timer
                .as_ref()
                .is_some_and(|timer| timer.after_current_track)
            {
                session.transport.clear_sleep_timer();
                break;
            }
            if repeated {
                break;
            }
            let resume = finished.clone();
            let loop_start = session.transport.ab_loop.as_ref().and_then(|looped| {
                (honor_loop
                    && looped.source_key == finished.source_key
                    && looped.points.end_secs.is_some())
                .then_some(looped.points.start_secs)
            });
            let result = if let Some(start) = loop_start {
                self.restart_ab_loop(session, &id, start)
                    .map_err(|error| NavigationError {
                        track_id: id,
                        error,
                    })
            } else if session.audio_settings.repeat_mode == RepeatMode::One {
                repeated = true;
                self.start_track(session, &id)
                    .map_err(|error| NavigationError {
                        track_id: id,
                        error,
                    })
            } else {
                self.next_track(session, sample)
            };
            match result {
                Ok(next) => sample = next,
                Err(NavigationError { track_id, error }) => {
                    session.finish_listening();
                    session.transport.capture_resume(resume);
                    let playback = Playback {
                        track_id: Some(track_id),
                        phase: Phase::Error,
                        error: Some(error),
                        ..Playback::default()
                    };
                    session.transport.advance_error = Some(playback.clone());
                    return Sample {
                        playback,
                        finished: None,
                    };
                }
            }
        }
        if sample.finished.is_none() {
            return sample;
        }
        session
            .stop_playback(sample)
            .unwrap_or_else(|error| Sample {
                playback: Playback {
                    phase: Phase::Error,
                    error: Some(error),
                    ..Playback::default()
                },
                finished: None,
            })
    }

    fn checkpoint_playback(
        &self,
        session: &mut Session,
        now: Instant,
        force: bool,
    ) -> Option<String> {
        let transport = &mut session.transport;
        if !force
            && transport
                .last_checkpoint
                .is_some_and(|last| now.saturating_duration_since(last) < CHECKPOINT_INTERVAL)
        {
            return None;
        }
        transport.last_checkpoint = Some(now);
        let mut last_error = None;
        let history = self.history.as_ref();
        transport.pending.retain_mut(|listen| {
            if let Err(error) = listen.checkpoint(history) {
                last_error = Some(error);
                true
            } else {
                false
            }
        });
        if let Some(listen) = &mut transport.listening {
            if let Err(error) = listen.checkpoint(history) {
                last_error = Some(error);
            }
            let resume = listen.resume_state();
            transport.capture_resume(resume);
        }
        if transport.resume_dirty {
            match self.user_data.save_resume_state(transport.resume.as_ref()) {
                Ok(()) => transport.resume_dirty = false,
                Err(error) => last_error = Some(error),
            }
        }
        last_error
    }
}

fn replay_gain(track: Option<&Track>, mode: ReplayGainMode) -> f64 {
    track
        .and_then(|track| match mode {
            ReplayGainMode::Off => None,
            ReplayGainMode::Track => track.replaygain_track_db,
            ReplayGainMode::Album => track.replaygain_album_db.or(track.replaygain_track_db),
        })
        .filter(|gain| gain.is_finite())
        .unwrap_or(0.0)
}

#[cfg(test)]
pub(super) struct NoListeningStore;

#[cfg(test)]
impl ListeningStore for NoListeningStore {
    fn checkpoint(&self, _: &str, _: &str, _: &Track, _: u64, _: u64) -> Result<(), String> {
        Ok(())
    }

    fn history(&self, _: u32, _: u32) -> Result<super::listening::ListeningHistory, String> {
        Ok(super::listening::ListeningHistory::default())
    }
}

#[cfg(test)]
mod tests;
