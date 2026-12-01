use super::listening::ListeningStore;
use super::{lock, now_unix, Command, Reply, Service, Session};
use crate::domain::{Library, Phase, Playback, Track};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::{mpsc, Arc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use uuid::Uuid;

const OBSERVE_INTERVAL: Duration = Duration::from_millis(250);
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(3);

pub struct PlaybackMonitor {
    stop: mpsc::Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl PlaybackMonitor {
    pub fn shutdown(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = self.stop.send(());
            let _ = worker.join();
        }
    }
}

impl Drop for PlaybackMonitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Default)]
pub(super) struct Transport {
    listening: Option<ListenSession>,
    pending: Vec<ListenSession>,
    last_checkpoint: Option<Instant>,
    advance_error: Option<Playback>,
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

    fn observe_position(&mut self, position: f64, after_seek: bool) {
        if !position.is_finite() || position < 0.0 {
            return;
        }
        if self.playing && !after_seek && position > self.position {
            self.listened_secs += position - self.position;
        }
        self.position = position;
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

fn source_key(library: &Library, root: &Path, track: &Track) -> String {
    if library.drive.is_some() {
        // Drive track IDs already contain the account and file keys.
        format!("drive:{}", track.id.replace('\\', "/"))
    } else {
        let root_key = hex::encode(Sha256::digest(root.as_os_str().as_encoded_bytes()));
        format!("local:{root_key}/{}", track.id)
    }
}

impl Session {
    pub(super) fn finish_listening(&mut self) {
        if let Some(listen) = self.transport.listening.take() {
            if listen.listened_ms() > listen.checkpointed_ms {
                self.transport.pending.push(listen);
            }
        }
    }

    pub(super) fn sample_playback(&mut self, after_seek: bool) -> (Playback, Option<String>) {
        let mut playback = self.audio.state();
        let finished = self.audio.take_finished();
        let mut finished_id = None;
        if let Some(listen) = &mut self.transport.listening {
            if let Some((id, position)) = finished.filter(|(id, _)| *id == listen.track.id) {
                listen.observe_position(position, after_seek);
                finished_id = Some(id);
                self.finish_listening();
                playback = Playback::default();
            } else if playback.track_id.as_deref() == Some(&listen.track.id)
                && matches!(playback.phase, Phase::Playing | Phase::Paused)
            {
                listen.observe_position(playback.position_secs, after_seek);
                listen.playing = playback.phase == Phase::Playing;
            } else {
                self.finish_listening();
            }
        }
        if !matches!(playback.phase, Phase::Playing | Phase::Paused) {
            self.playing_root = None;
        }
        let playback = self.transport.advance_error.clone().unwrap_or(playback);
        (playback, finished_id)
    }

    pub(super) fn stop_playback(&mut self) -> Result<Playback, String> {
        self.sample_playback(false);
        let result = self.audio.stop();
        self.transport.advance_error = None;
        let (playback, _) = self.sample_playback(false);
        result.map(|()| playback)
    }

    fn adjacent_track(&self, id: &str, next: bool) -> Option<String> {
        let tracks = &self.library.tracks;
        let index = tracks.iter().position(|track| track.id == id)?;
        let index = if next {
            index + 1
        } else {
            index.checked_sub(1)?
        };
        tracks.get(index).map(|track| track.id.clone())
    }
}

impl Service {
    pub fn start_playback_monitor(self: &Arc<Self>) -> Result<PlaybackMonitor, String> {
        let (stop, signal) = mpsc::channel();
        let service = Arc::clone(self);
        let worker = thread::Builder::new()
            .name("feoms-playback".into())
            .spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    signal.recv_timeout(OBSERVE_INTERVAL)
                {
                    service.observe_playback(Instant::now());
                }
                service.shutdown_playback();
            })
            .map_err(|error| format!("Не удалось запустить наблюдение за плеером: {error}"))?;
        Ok(PlaybackMonitor {
            stop,
            worker: Some(worker),
        })
    }

    fn observe_playback(&self, now: Instant) {
        if let Ok(mut session) = lock(&self.session) {
            let mut terminal = false;
            if session.playing_root.is_some() {
                let listening = session.transport.listening.is_some();
                let (playback, finished) = session.sample_playback(false);
                terminal = listening && session.transport.listening.is_none();
                self.advance_after_finish(&mut session, playback, finished);
            }
            self.checkpoint_playback(&mut session, now, terminal);
        }
    }

    fn shutdown_playback(&self) {
        if let Ok(mut session) = lock(&self.session) {
            let _ = session.stop_playback();
            session.finish_listening();
            if self
                .checkpoint_playback(&mut session, Instant::now(), true)
                .is_some()
            {
                if let Some(error) = self.checkpoint_playback(&mut session, Instant::now(), true) {
                    eprintln!("Не удалось сохранить историю прослушивания: {error}");
                }
            }
        }
    }

    pub(super) fn playback_command(&self, command: Command) -> Result<Reply, String> {
        if matches!(command, Command::Seek { position_secs } if !position_secs.is_finite() || position_secs < 0.0)
        {
            return Err("Позиция воспроизведения должна быть неотрицательным числом.".into());
        }

        let mut session = lock(&self.session)?;
        let listening = session.transport.listening.is_some();
        let (before, finished) = session.sample_playback(false);
        let checkpoint = !matches!(command, Command::State)
            || listening && session.transport.listening.is_none();
        let playback = match command {
            Command::State => Ok(self.advance_after_finish(&mut session, before, finished)),
            Command::Play { id } => self
                .start_track(&mut session, &id)
                .map(|(state, end)| self.advance_after_finish(&mut session, state, end)),
            Command::Next | Command::Previous => {
                let next = matches!(command, Command::Next);
                if let Some(current) = finished.as_deref().or(before.track_id.as_deref()) {
                    if let Some(id) = session.adjacent_track(current, next) {
                        self.start_track(&mut session, &id)
                            .map(|(state, end)| self.advance_after_finish(&mut session, state, end))
                    } else if next {
                        session.stop_playback()
                    } else {
                        Ok(before)
                    }
                } else {
                    Ok(before)
                }
            }
            Command::Stop => session.stop_playback(),
            Command::Pause => {
                let result = session.audio.pause();
                let (state, _) = session.sample_playback(false);
                result.map(|()| state)
            }
            Command::Resume => {
                self.advance_after_finish(&mut session, before, finished);
                let result = session.audio.resume();
                let (state, end) = session.sample_playback(false);
                result.map(|()| self.advance_after_finish(&mut session, state, end))
            }
            Command::Seek { position_secs } => {
                if finished.is_some() {
                    self.advance_after_finish(&mut session, before, finished);
                    Err("Воспроизведение завершилось до перемотки.".into())
                } else {
                    let duration = session
                        .transport
                        .listening
                        .as_ref()
                        .and_then(|s| s.track.duration_secs);
                    // JSON can round the timeline's right edge to a neighboring float.
                    // Audio positions exclude that edge, so seek from the indexed end.
                    let target = match duration {
                        Some(end)
                            if end.is_finite()
                                && end > 0.0
                                && (end - position_secs).abs() <= 2.0 * f64::EPSILON * end =>
                        {
                            (end - 0.001).max(0.0)
                        }
                        _ => position_secs,
                    };
                    let result = session.audio.seek(target);
                    let (state, end) = session.sample_playback(result.is_ok());
                    let state = self.advance_after_finish(&mut session, state, end);
                    result.map(|()| state)
                }
            }
            _ => unreachable!("playback command"),
        };
        self.checkpoint_playback(&mut session, Instant::now(), checkpoint);
        playback.map(Reply::Playback)
    }

    fn start_track(
        &self,
        session: &mut Session,
        id: &str,
    ) -> Result<(Playback, Option<String>), String> {
        let library = &session.library;
        let track = library
            .tracks
            .iter()
            .find(|track| track.id == id)
            .ok_or("Трек отсутствует в выбранной медиатеке.")?
            .clone();
        let root = library
            .folder
            .as_ref()
            .ok_or("Выберите папку с музыкой.")?
            .clone();
        let path = self.collection.resolve(&root, id)?;
        let source = source_key(library, &root, &track);
        if session.playing_root.is_some() {
            session.sample_playback(false);
        }
        let started_at = now_unix();
        let result = session.audio.play(id, &path);
        session.transport.advance_error = None;
        if result.is_ok() {
            session.finish_listening();
            session.transport.listening = Some(ListenSession::new(source, track, started_at));
            session.playing_root = Some(root);
        }
        let sample = session.sample_playback(false);
        result.map(|()| sample)
    }

    pub(super) fn advance_after_finish(
        &self,
        session: &mut Session,
        mut playback: Playback,
        mut finished: Option<String>,
    ) -> Playback {
        while let Some(id) = finished {
            let Some(next) = session.adjacent_track(&id, true) else {
                break;
            };
            match self.start_track(session, &next) {
                Ok(sample) => (playback, finished) = sample,
                Err(error) => {
                    playback = Playback {
                        track_id: Some(next),
                        phase: Phase::Error,
                        error: Some(error),
                        ..Playback::default()
                    };
                    session.transport.advance_error = Some(playback.clone());
                    break;
                }
            }
        }
        playback
    }

    pub(super) fn checkpoint_playback(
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
        }
        last_error
    }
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
