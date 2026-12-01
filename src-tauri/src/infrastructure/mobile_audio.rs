use super::probe::{audio_track, duration_secs, open_format};
use crate::application::ports::Audio;
use crate::domain::{Phase, Playback};
use rodio::{
    cpal::BufferSize, ChannelCount, DeviceSinkBuilder, DeviceSinkError, MixerDeviceSink, Player,
    SampleRate, Source,
};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use symphonia::core::codecs::audio::AudioDecoder;
use symphonia::core::formats::{FormatReader, SeekMode, SeekTo};
use symphonia::core::units::{Time, TimeBase, Timestamp};
use symphonia::default::get_codecs;

const POLL_INTERVAL: Duration = Duration::from_millis(100);
const OUTPUT_DRAIN: Duration = Duration::from_millis(250);
const WORKER_UNAVAILABLE: &str = "Поток воспроизведения завершился.";

#[derive(Default)]
pub struct AudioEngine {
    worker: Option<Worker>,
    playback: Playback,
}

struct Worker {
    requests: Sender<Request>,
    thread: JoinHandle<()>,
}

enum Action {
    Play { id: String, path: PathBuf },
    Seek(f64),
    SetPaused(bool),
    Stop,
    State,
    TakeFinished,
}

type Finished = (String, f64);

struct Request {
    action: Action,
    reply: Sender<(Playback, Result<Option<Finished>, String>)>,
}

impl AudioEngine {
    pub fn new() -> Self {
        Self::default()
    }

    fn start_worker(&mut self) -> Result<(), String> {
        if self.worker.is_none() {
            let (requests, receiver) = mpsc::channel();
            // CPAL's stream is created, used and dropped on this thread. The
            // application port only holds the Send command endpoint.
            let thread = thread::Builder::new()
                .name("feoms-audio".into())
                .spawn(move || Output::default().run(receiver))
                .map_err(|error| {
                    self.worker_failed(format!("Не удалось запустить плеер: {error}"))
                })?;
            self.worker = Some(Worker { requests, thread });
        }
        Ok(())
    }

    fn worker_failed(&mut self, error: String) -> String {
        self.worker = None;
        self.playback.phase = Phase::Error;
        self.playback.error = Some(error.clone());
        error
    }

    fn request(&mut self, action: Action) -> Result<Option<Finished>, String> {
        let Some(worker) = &self.worker else {
            return Ok(None);
        };
        let (reply, response) = mpsc::channel();
        worker
            .requests
            .send(Request { action, reply })
            .map_err(|_| self.worker_failed(WORKER_UNAVAILABLE.into()))?;
        let (playback, result) = response
            .recv()
            .map_err(|_| self.worker_failed(WORKER_UNAVAILABLE.into()))?;
        self.playback = playback;
        result
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        if let Some(Worker { requests, thread }) = self.worker.take() {
            drop(requests);
            let _ = thread.join();
        }
    }
}

impl Audio for AudioEngine {
    fn play(&mut self, id: &str, path: &Path) -> Result<(), String> {
        self.playback = Playback {
            track_id: Some(id.into()),
            ..Playback::default()
        };
        self.start_worker()?;
        self.request(Action::Play {
            id: id.into(),
            path: path.into(),
        })
        .map(drop)
    }

    fn pause(&mut self) -> Result<(), String> {
        self.request(Action::SetPaused(true)).map(drop)
    }

    fn resume(&mut self) -> Result<(), String> {
        self.request(Action::SetPaused(false)).map(drop)
    }

    fn stop(&mut self) -> Result<(), String> {
        self.request(Action::Stop)?;
        self.playback = Playback::default();
        Ok(())
    }

    fn seek(&mut self, seconds: f64) -> Result<(), String> {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err("Недопустимая позиция перемотки.".into());
        }
        if self.worker.is_none() {
            return Err("Нет активного аудиофайла.".into());
        }
        self.request(Action::Seek(seconds)).map(drop)
    }

    fn state(&mut self) -> Playback {
        let _ = self.request(Action::State);
        self.playback.clone()
    }

    fn take_finished(&mut self) -> Option<Finished> {
        self.request(Action::TakeFinished).ok().flatten()
    }
}

#[derive(Default)]
struct Output {
    active: Option<PlayingTrack>,
    playback: Playback,
    finished: Option<Finished>,
}

impl Output {
    fn run(&mut self, requests: Receiver<Request>) {
        loop {
            let request = if self.active.is_some() && self.playback.phase != Phase::Paused {
                match requests.recv_timeout(POLL_INTERVAL) {
                    Ok(request) => request,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        self.refresh();
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match requests.recv() {
                    Ok(request) => request,
                    Err(_) => break,
                }
            };

            self.refresh();
            let result = match request.action {
                Action::Play { id, path } => self.play(id, path).map(|()| None),
                Action::Seek(seconds) => self.seek(seconds).map(|()| None),
                Action::SetPaused(paused) => {
                    self.set_paused(paused);
                    Ok(None)
                }
                Action::Stop => {
                    self.active = None;
                    self.playback = Playback::default();
                    self.finished = None;
                    Ok(None)
                }
                Action::State => Ok(None),
                Action::TakeFinished => Ok(self.finished.take()),
            };
            let _ = request.reply.send((self.playback.clone(), result));
        }
    }

    fn play(&mut self, id: String, path: PathBuf) -> Result<(), String> {
        self.active = None;
        self.finished = None;
        self.playback = Playback {
            track_id: Some(id),
            ..Playback::default()
        };
        let source = DecodedAudio::open(&path).map_err(|error| self.fail(error))?;
        self.start(path, source, false)
    }

    fn seek(&mut self, seconds: f64) -> Result<(), String> {
        let Some(active) = &self.active else {
            return Err("Нет активного аудиофайла.".into());
        };
        if active
            .duration
            .is_some_and(|end| seconds >= end.as_secs_f64())
        {
            return Err("Позиция перемотки за пределами аудиофайла.".into());
        }
        let path = active.path.clone();
        let paused = self.playback.phase == Phase::Paused;
        // Prepare the decoder on the worker. A rejected seek leaves the current source intact.
        let mut source = DecodedAudio::open(&path)?;
        source.seek(seconds)?;
        self.start(path, source, paused)
    }

    fn start(&mut self, path: PathBuf, source: DecodedAudio, paused: bool) -> Result<(), String> {
        // Dropping the stream flushes output queued for the previous position.
        self.active = None;
        let active = PlayingTrack::open(path, source, paused).map_err(|error| self.fail(error))?;
        self.playback.position_secs = active.start_secs;
        self.playback.phase = if paused {
            Phase::Paused
        } else {
            Phase::Playing
        };
        self.active = Some(active);
        Ok(())
    }

    fn fail(&mut self, error: String) -> String {
        self.active = None;
        self.finished = None;
        self.playback.phase = Phase::Error;
        self.playback.error = Some(error.clone());
        error
    }

    fn refresh(&mut self) {
        let Some(active) = &mut self.active else {
            return;
        };
        for event in active.events.try_iter() {
            match event {
                TrackEvent::Eof(position) => {
                    // The mixer consumed the source. Keep the output alive until queued samples
                    // have had time to reach the device, then allow the next track to begin.
                    active.draining = Some((Instant::now() + active.drain_time, position));
                }
                TrackEvent::Error(error) => {
                    self.fail(error);
                    return;
                }
            }
        }
        if let Some((deadline, position)) = active.draining {
            if self.playback.phase == Phase::Playing && Instant::now() >= deadline {
                self.finished = self.playback.track_id.take().map(|id| (id, position));
                self.active = None;
                self.playback = Playback::default();
            }
            return;
        }
        if self.playback.phase == Phase::Playing {
            let position = active.start_secs + active.player.get_pos().as_secs_f64();
            self.playback.position_secs = active
                .duration
                .map_or(position, |end| position.min(end.as_secs_f64()));
        }
    }

    fn set_paused(&mut self, paused: bool) {
        if let Some(active) = &self.active {
            if paused {
                active.player.pause();
                self.playback.phase = Phase::Paused;
            } else {
                active.player.play();
                self.playback.phase = Phase::Playing;
            }
        }
    }
}

struct PlayingTrack {
    path: PathBuf,
    player: Player,
    _sink: MixerDeviceSink,
    events: Receiver<TrackEvent>,
    duration: Option<Duration>,
    start_secs: f64,
    drain_time: Duration,
    draining: Option<(Instant, f64)>,
}

enum TrackEvent {
    Eof(f64),
    Error(String),
}

impl PlayingTrack {
    fn open(path: PathBuf, mut source: DecodedAudio, paused: bool) -> Result<Self, String> {
        let (report, events) = mpsc::sync_channel(2);
        source.events = Some(report.clone());
        let output_error = |error: DeviceSinkError| {
            let detail = error.source().unwrap_or(&error);
            format!("Не удалось открыть устройство вывода звука: {detail}")
        };
        let mut sink = DeviceSinkBuilder::from_default_device()
            .map_err(output_error)?
            .with_error_callback(move |error| {
                let _ = report.try_send(TrackEvent::Error(format!(
                    "Ошибка устройства вывода звука: {error}"
                )));
            })
            .open_sink_or_fallback()
            .map_err(output_error)?;
        sink.log_on_drop(false);
        if let Ok(TrackEvent::Error(error)) = events.try_recv() {
            return Err(error);
        }

        let drain_time = match *sink.config().buffer_size() {
            BufferSize::Fixed(frames) => {
                let period = f64::from(frames) / f64::from(sink.config().sample_rate().get());
                OUTPUT_DRAIN.max(Duration::from_secs_f64(2.0 * period))
            }
            BufferSize::Default => OUTPUT_DRAIN,
        };
        let duration = source.total_duration();
        let start_secs = source.start_secs;
        let player = Player::connect_new(sink.mixer());
        if paused {
            player.pause();
        }
        player.append(source);
        Ok(Self {
            path,
            player,
            _sink: sink,
            events,
            duration,
            start_secs,
            drain_time,
            draining: None,
        })
    }
}

// Rodio pulls interleaved PCM from Symphonia a packet at a time. The decoded
// buffer is reused for the entire file.
struct DecodedAudio {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    start_ts: Timestamp,
    duration: Option<Duration>,
    spec: Option<(ChannelCount, SampleRate)>,
    samples: Vec<f32>,
    next_sample: usize,
    start_secs: f64,
    samples_emitted: u64,
    finished: bool,
    events: Option<SyncSender<TrackEvent>>,
}

impl DecodedAudio {
    fn open(path: &Path) -> Result<Self, String> {
        let format = open_format(path)?;
        let (track, parameters) = audio_track(format.as_ref())
            .ok_or("В файле не найдена поддерживаемая аудиодорожка.")?;
        let decoder = get_codecs()
            .make_audio_decoder(parameters, &Default::default())
            .map_err(|error| format!("Не удалось открыть аудиодорожку: {error}"))?;
        let track_id = track.id;
        let duration = duration_secs(track, parameters.sample_rate)
            .and_then(|secs| Duration::try_from_secs_f64(secs).ok());
        let mut source = Self {
            decoder,
            track_id,
            time_base: track.time_base,
            start_ts: track.start_ts,
            format,
            duration,
            spec: None,
            samples: Vec::new(),
            next_sample: 0,
            start_secs: 0.0,
            samples_emitted: 0,
            finished: false,
            events: None,
        };
        if source.decode_packet()?.is_none() {
            return Err("В аудиофайле нет отсчётов для воспроизведения.".into());
        }
        Ok(source)
    }

    fn seek(&mut self, seconds: f64) -> Result<(), String> {
        let base = self
            .time_base
            .ok_or("Перемотка этого аудиофайла не поддерживается.")?;
        let origin = base
            .calc_time(self.start_ts)
            .ok_or("Недопустимое начало аудиодорожки.")?;
        let target = Time::try_from_secs_f64(origin.as_secs_f64() + seconds)
            .and_then(|time| base.calc_timestamp(time))
            .ok_or("Недопустимая позиция перемотки.")?;
        self.format
            .seek(
                SeekMode::Accurate,
                SeekTo::Timestamp {
                    ts: target,
                    track_id: self.track_id,
                },
            )
            .map_err(|error| format!("Не удалось перемотать аудио: {error}"))?;
        self.decoder.reset();

        // Decode the preroll and discard samples before the requested source position.
        while let Some(pts) = self.decode_packet()? {
            let packet_secs = base
                .calc_time(pts)
                .ok_or("Недопустимая позиция аудиодорожки.")?
                .as_secs_f64()
                - origin.as_secs_f64();
            let rate = f64::from(self.sample_rate().get());
            let channels = usize::from(self.channels().get());
            let skip_frames = ((seconds - packet_secs) * rate).round().max(0.0) as usize;
            if skip_frames < self.samples.len() / channels {
                self.next_sample = skip_frames * channels;
                self.start_secs = (packet_secs + skip_frames as f64 / rate).max(0.0);
                return Ok(());
            }
        }
        Err("Позиция перемотки за пределами аудиофайла.".into())
    }

    fn decode_packet(&mut self) -> Result<Option<Timestamp>, String> {
        while let Some(packet) = self
            .format
            .next_packet()
            .map_err(|error| format!("Ошибка чтения аудиодорожки: {error}"))?
        {
            if packet.track_id != self.track_id {
                continue;
            }
            let audio = self
                .decoder
                .decode(&packet)
                .map_err(|error| format!("Ошибка декодирования аудиодорожки: {error}"))?;
            if audio.frames() == 0 {
                continue;
            }
            let channels = u16::try_from(audio.spec().channels().count())
                .ok()
                .and_then(ChannelCount::new)
                .ok_or("Некорректное число каналов аудиодорожки.")?;
            let rate = SampleRate::new(audio.spec().rate())
                .ok_or("Некорректная частота дискретизации аудиодорожки.")?;
            if self.spec.is_some_and(|spec| spec != (channels, rate)) {
                return Err("Параметры аудиодорожки изменились во время воспроизведения.".into());
            }
            self.spec = Some((channels, rate));
            self.samples.resize(audio.samples_interleaved(), 0.0);
            audio.copy_to_slice_interleaved(&mut self.samples);
            self.next_sample = 0;
            return Ok(Some(packet.pts.saturating_add(packet.trim_start)));
        }
        Ok(None)
    }
}

impl Iterator for DecodedAudio {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        if self.next_sample == self.samples.len() {
            match self.decode_packet() {
                Ok(Some(_)) => {}
                result => {
                    self.finished = true;
                    if let Some(events) = &self.events {
                        let event = match result {
                            Err(error) => TrackEvent::Error(error),
                            Ok(_) => {
                                let samples_per_second = f64::from(self.sample_rate().get())
                                    * f64::from(self.channels().get());
                                TrackEvent::Eof(
                                    self.start_secs
                                        + self.samples_emitted as f64 / samples_per_second,
                                )
                            }
                        };
                        let _ = events.try_send(event);
                    }
                    return None;
                }
            }
        }
        let sample = self.samples[self.next_sample];
        self.next_sample += 1;
        self.samples_emitted += 1;
        Some(sample)
    }
}

impl Source for DecodedAudio {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        self.spec.expect("first packet was decoded when opened").0
    }

    fn sample_rate(&self) -> SampleRate {
        self.spec.expect("first packet was decoded when opened").1
    }

    fn total_duration(&self) -> Option<Duration> {
        self.duration
    }
}
