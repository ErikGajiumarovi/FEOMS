use super::probe::{audio_track, duration_secs, open_format};
use crate::application::ports::Audio;
use crate::domain::{
    compute_dsp_preamp_db, sanitized_gain_db, sanitized_speed, sanitized_volume, EqualizerSettings,
    Phase, Playback, EQUALIZER_FREQUENCIES,
};
use rodio::{
    cpal::BufferSize, ChannelCount, DeviceSinkBuilder, DeviceSinkError, MixerDeviceSink, Player,
    SampleRate, Source,
};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::{
    mpsc::{self, Receiver, Sender, SyncSender},
    Arc, Mutex,
};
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
    dsp: DspParams,
}

struct Worker {
    requests: Sender<Request>,
    thread: JoinHandle<()>,
}

enum Action {
    Play {
        id: String,
        path: PathBuf,
    },
    Seek(f64),
    SetPaused(bool),
    SetVolume(f64),
    SetMuted(bool),
    SetSpeed(f64),
    SetDsp {
        gain_db: f64,
        equalizer: EqualizerSettings,
    },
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
            let playback = self.playback.clone();
            let dsp = self.dsp.clone();
            let thread = thread::Builder::new()
                .name("feoms-audio".into())
                .spawn(move || Output::new(playback, dsp).run(receiver))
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
            volume: self.playback.volume,
            muted: self.playback.muted,
            speed: self.playback.speed,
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
        self.playback = Playback {
            volume: self.playback.volume,
            muted: self.playback.muted,
            speed: self.playback.speed,
            ..Playback::default()
        };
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

    fn set_volume(&mut self, volume: f64) -> Result<(), String> {
        self.start_worker()?;
        self.request(Action::SetVolume(sanitized_volume(volume)))
            .map(drop)
    }

    fn set_muted(&mut self, muted: bool) -> Result<(), String> {
        self.start_worker()?;
        self.request(Action::SetMuted(muted)).map(drop)
    }

    fn set_speed(&mut self, speed: f64) -> Result<(), String> {
        self.start_worker()?;
        self.request(Action::SetSpeed(sanitized_speed(speed)))
            .map(drop)
    }

    fn set_audio_dsp(&mut self, gain_db: f64, equalizer: &EqualizerSettings) -> Result<(), String> {
        self.start_worker()?;
        let dsp = DspParams {
            gain_db: sanitized_gain_db(gain_db),
            equalizer: equalizer.sanitized(),
        };
        self.request(Action::SetDsp {
            gain_db: dsp.gain_db,
            equalizer: dsp.equalizer.clone(),
        })?;
        self.dsp = dsp;
        Ok(())
    }

    fn state(&mut self) -> Playback {
        let _ = self.request(Action::State);
        self.playback.clone()
    }

    fn take_finished(&mut self) -> Option<Finished> {
        self.request(Action::TakeFinished).ok().flatten()
    }
}

struct Output {
    active: Option<PlayingTrack>,
    playback: Playback,
    finished: Option<Finished>,
    volume: f32,
    muted: bool,
    speed: f32,
    gain_db: f64,
    equalizer: EqualizerSettings,
}

impl Output {
    fn new(playback: Playback, dsp: DspParams) -> Self {
        Self {
            active: None,
            finished: None,
            volume: playback.volume as f32,
            muted: playback.muted,
            speed: playback.speed as f32,
            gain_db: dsp.gain_db,
            equalizer: dsp.equalizer,
            playback,
        }
    }

    fn stopped_state(&self) -> Playback {
        Playback {
            volume: self.playback.volume,
            muted: self.muted,
            speed: self.playback.speed,
            ..Playback::default()
        }
    }

    fn effective_volume(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.volume
        }
    }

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
                Action::SetVolume(volume) => {
                    self.volume = volume as f32;
                    self.playback.volume = volume;
                    self.apply_volume();
                    Ok(None)
                }
                Action::SetMuted(muted) => {
                    self.muted = muted;
                    self.playback.muted = muted;
                    self.apply_volume();
                    Ok(None)
                }
                Action::SetSpeed(speed) => {
                    if let Some(active) = &mut self.active {
                        active.set_speed(speed as f32);
                    }
                    self.speed = speed as f32;
                    self.playback.speed = speed;
                    Ok(None)
                }
                Action::SetDsp { gain_db, equalizer } => {
                    if let Some(active) = &self.active {
                        let mut dsp = active.dsp.lock().unwrap_or_else(|error| error.into_inner());
                        dsp.gain_db = gain_db;
                        dsp.equalizer.clone_from(&equalizer);
                    }
                    self.gain_db = gain_db;
                    self.equalizer = equalizer;
                    Ok(None)
                }
                Action::Stop => {
                    self.active = None;
                    self.playback = self.stopped_state();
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
            ..self.stopped_state()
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
        let dsp = DspParams {
            gain_db: self.gain_db,
            equalizer: self.equalizer.clone(),
        };
        let active = PlayingTrack::open(
            path,
            source,
            paused,
            self.effective_volume(),
            self.speed,
            dsp,
        )
        .map_err(|error| self.fail(error))?;
        self.playback.position_secs = active.clock_source_secs;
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
                self.playback = self.stopped_state();
            }
            return;
        }
        if self.playback.phase == Phase::Playing {
            // Rodio can rescale the unfinished span when a speed change takes effect.
            self.playback.position_secs = self
                .playback
                .position_secs
                .max(active.current_source_secs());
        }
    }

    fn apply_volume(&self) {
        if let Some(active) = &self.active {
            active.player.set_volume(self.effective_volume());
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
    clock_source_secs: f64,
    clock_player_secs: f64,
    clock_speed: f64,
    dsp: Arc<Mutex<DspParams>>,
    drain_time: Duration,
    draining: Option<(Instant, f64)>,
}

enum TrackEvent {
    Eof(f64),
    Error(String),
}

impl PlayingTrack {
    fn open(
        path: PathBuf,
        mut source: DecodedAudio,
        paused: bool,
        volume: f32,
        speed: f32,
        dsp: DspParams,
    ) -> Result<Self, String> {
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
        player.set_volume(volume);
        player.set_speed(speed);
        let dsp = Arc::new(Mutex::new(dsp));
        source.dsp_params = Some(Arc::clone(&dsp));
        source.process_packet();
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
            clock_source_secs: start_secs,
            clock_player_secs: 0.0,
            clock_speed: f64::from(speed),
            dsp,
            drain_time,
            draining: None,
        })
    }

    fn current_source_secs(&self) -> f64 {
        self.source_secs_at(self.player.get_pos().as_secs_f64())
    }

    fn source_secs_at(&self, player_secs: f64) -> f64 {
        source_clock(
            self.clock_source_secs,
            self.clock_player_secs,
            self.clock_speed,
            player_secs,
            self.duration,
        )
    }

    fn set_speed(&mut self, speed: f32) {
        let player_secs = self.player.get_pos().as_secs_f64();
        self.clock_source_secs = self.source_secs_at(player_secs);
        self.clock_player_secs = player_secs;
        self.clock_speed = f64::from(speed);
        self.player.set_speed(speed);
    }
}

fn source_clock(
    source_anchor: f64,
    player_anchor: f64,
    speed: f64,
    player_secs: f64,
    duration: Option<Duration>,
) -> f64 {
    let position = source_anchor + (player_secs - player_anchor).max(0.0) * speed;
    duration.map_or(position, |end| position.min(end.as_secs_f64()))
}

#[derive(Clone, Default, PartialEq)]
struct DspParams {
    gain_db: f64,
    equalizer: EqualizerSettings,
}

#[derive(Default)]
struct AudioDsp {
    params: DspParams,
    spec: Option<(u32, usize)>,
    gain: f64,
    filters: Vec<Biquad>,
    delays: Vec<[Delay; 10]>,
}

impl AudioDsp {
    fn configure(&mut self, sample_rate: u32, channels: usize, params: &DspParams) {
        let spec = Some((sample_rate, channels));
        if self.spec == spec && self.params == *params {
            return;
        }
        self.params.clone_from(params);
        self.spec = spec;
        self.gain = 10_f64.powf(compute_dsp_preamp_db(params.gain_db, &params.equalizer) / 20.0);
        self.filters.clear();
        self.delays.clear();
        if params.equalizer.enabled {
            let nyquist = f64::from(sample_rate) * 0.49;
            for (freq, gain) in EQUALIZER_FREQUENCIES
                .into_iter()
                .zip(params.equalizer.bands)
            {
                if f64::from(freq) < nyquist && gain != 0.0 {
                    self.filters.push(Biquad::peaking(freq, sample_rate, gain));
                }
            }
            if !self.filters.is_empty() {
                self.delays.resize(channels, [Delay::default(); 10]);
            }
        }
    }

    fn process(&mut self, samples: &mut [f32]) {
        if self.params.gain_db == 0.0 && !self.params.equalizer.enabled {
            return;
        }
        if self.filters.is_empty() {
            for sample in samples {
                *sample = (finite_sample(*sample) * self.gain).clamp(-1.0, 1.0) as f32;
            }
            return;
        }
        for frame in samples.chunks_exact_mut(self.delays.len()) {
            for (sample, delays) in frame.iter_mut().zip(&mut self.delays) {
                let mut output = finite_sample(*sample) * self.gain;
                for (filter, delay) in self.filters.iter().zip(delays) {
                    output = filter.apply(output, delay);
                }
                *sample = output.clamp(-1.0, 1.0) as f32;
            }
        }
    }
}

fn finite_sample(sample: f32) -> f64 {
    if sample.is_finite() {
        f64::from(sample)
    } else {
        0.0
    }
}

struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

#[derive(Clone, Copy, Default)]
struct Delay {
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl Biquad {
    fn peaking(frequency: u32, sample_rate: u32, gain_db: f32) -> Self {
        let omega = std::f64::consts::TAU * f64::from(frequency) / f64::from(sample_rate);
        let amplitude = 10_f64.powf(f64::from(gain_db) / 40.0);
        let alpha = omega.sin() / (2.0 * 1.41);
        let a0 = 1.0 + alpha / amplitude;
        let b1 = -2.0 * omega.cos() / a0;
        Self {
            b0: (1.0 + alpha * amplitude) / a0,
            b1,
            b2: (1.0 - alpha * amplitude) / a0,
            a1: b1,
            a2: (1.0 - alpha / amplitude) / a0,
        }
    }

    fn apply(&self, input: f64, delay: &mut Delay) -> f64 {
        let output = self.b0 * input + self.b1 * delay.x1 + self.b2 * delay.x2
            - self.a1 * delay.y1
            - self.a2 * delay.y2;
        *delay = Delay {
            x1: input,
            x2: delay.x1,
            y1: output,
            y2: delay.y1,
        };
        output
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
    dsp_params: Option<Arc<Mutex<DspParams>>>,
    dsp: AudioDsp,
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
            dsp_params: None,
            dsp: AudioDsp::default(),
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

    fn process_packet(&mut self) {
        let Some(params) = &self.dsp_params else {
            return;
        };
        let (channels, rate) = self.spec.expect("packet was decoded");
        {
            let params = params.lock().unwrap_or_else(|error| error.into_inner());
            self.dsp
                .configure(rate.get(), usize::from(channels.get()), &params);
        }
        self.dsp.process(&mut self.samples[self.next_sample..]);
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
                Ok(Some(_)) => self.process_packet(),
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

fn speed_span_samples(rate: SampleRate, channels: ChannelCount) -> usize {
    // Rodio reconfigures the mixer resampler at span boundaries. Short, frame-aligned
    // spans also keep its position counter from rescaling time since the track began.
    rate.get().div_ceil(100) as usize * usize::from(channels.get())
}

impl Source for DecodedAudio {
    fn current_span_len(&self) -> Option<usize> {
        Some(speed_span_samples(self.sample_rate(), self.channels()))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_clock_anchors_seek_and_multiple_speeds() {
        let duration = Some(Duration::from_secs(30));
        let seek_position = 12.0;
        let before_speed_change = source_clock(seek_position, 0.0, 1.0, 5.0, duration);
        assert_eq!(before_speed_change, 17.0);
        assert_eq!(
            source_clock(before_speed_change, 5.0, 2.0, 4.9, duration),
            17.0
        );
        let before_slowdown = source_clock(before_speed_change, 5.0, 2.0, 8.0, duration);
        assert_eq!(before_slowdown, 23.0);
        assert_eq!(
            source_clock(before_slowdown, 8.0, 0.5, 10.0, duration),
            24.0
        );
        assert_eq!(
            source_clock(before_slowdown, 8.0, 2.0, 20.0, duration),
            30.0
        );
        assert_eq!(source_clock(before_slowdown, 8.0, 2.0, 20.0, None), 47.0);
    }

    struct ConstantSource;

    impl Iterator for ConstantSource {
        type Item = f32;

        fn next(&mut self) -> Option<f32> {
            Some(0.2)
        }
    }

    impl Source for ConstantSource {
        fn current_span_len(&self) -> Option<usize> {
            Some(speed_span_samples(self.sample_rate(), self.channels()))
        }

        fn channels(&self) -> ChannelCount {
            ChannelCount::new(1).unwrap()
        }

        fn sample_rate(&self) -> SampleRate {
            SampleRate::new(48_000).unwrap()
        }

        fn total_duration(&self) -> Option<Duration> {
            None
        }
    }

    #[test]
    fn rodio_mixer_clock_stays_continuous_and_tracks_live_speed() {
        let source = ConstantSource;
        let (mixer, output) = rodio::mixer::mixer(source.channels(), source.sample_rate());
        let player = Player::connect_new(&mixer);
        player.append(source);
        let mut output = output.peekable();
        assert!(output.peek().is_some());
        let mut pump = |secs: f64| {
            for _ in 0..(48_000.0 * secs) as usize {
                assert!(output.next().is_some());
            }
            player.get_pos().as_secs_f64()
        };

        let at_normal_speed = pump(1.0);
        assert!((at_normal_speed - 1.0).abs() < 0.035);
        player.set_speed(2.0);
        let at_double_speed = source_clock(at_normal_speed, at_normal_speed, 2.0, pump(1.0), None);
        assert!((at_double_speed - 3.0).abs() < 0.06, "{at_double_speed}");
        let player_anchor = player.get_pos().as_secs_f64();
        player.set_speed(0.5);
        let at_half_speed = source_clock(at_double_speed, player_anchor, 0.5, pump(2.0), None);
        assert!((at_half_speed - 4.0).abs() < 0.08, "{at_half_speed}");

        player.pause();
        let paused = pump(0.1);
        assert!((pump(0.5) - paused).abs() < 0.015);
    }

    #[test]
    fn dsp_bypasses_clean_pcm_and_applies_gain_with_clipping() {
        let mut dsp = AudioDsp::default();
        let mut samples = [0.25, -0.25, 0.8, -0.8, 1.25];
        let original = samples;
        dsp.configure(48_000, 1, &DspParams::default());
        dsp.process(&mut samples);
        assert_eq!(samples, original);

        let params = DspParams {
            gain_db: 20.0 * 2_f64.log10(),
            ..DspParams::default()
        };
        dsp.configure(48_000, 1, &params);
        dsp.process(&mut samples);
        assert_eq!(samples, [0.5, -0.5, 1.0, -1.0, 1.0]);
    }

    #[test]
    fn mobile_bass_boost_keeps_six_db_between_replay_gain_levels() {
        let equalizer = EqualizerSettings {
            enabled: true,
            bands: EqualizerSettings::preset_bands("bass_boost").unwrap(),
            ..EqualizerSettings::default()
        };
        let mut dsp = AudioDsp::default();
        let mut params = DspParams {
            gain_db: 0.0,
            equalizer,
        };
        dsp.configure(48_000, 2, &params);
        let neutral = dsp.gain;
        params.gain_db = -6.0;
        dsp.configure(48_000, 2, &params);
        assert!((20.0 * (neutral / dsp.gain).log10() - 6.0).abs() < 1e-9);
    }

    #[test]
    fn mobile_dsp_preserves_six_db_of_replay_gain_at_maximum_eq_boost() {
        let mut params = DspParams {
            gain_db: -18.0,
            ..DspParams::default()
        };
        params.equalizer.enabled = true;
        params.equalizer.bands[0] = 12.0;
        let mut dsp = AudioDsp::default();
        dsp.configure(48_000, 2, &params);
        let first = 20.0 * dsp.gain.log10();
        params.gain_db = -24.0;
        dsp.configure(48_000, 2, &params);
        let second = 20.0 * dsp.gain.log10();
        assert!((first + 30.0).abs() < 1e-9);
        assert!((second + 36.0).abs() < 1e-9);
        assert!((first - second - 6.0).abs() < 1e-9);
    }

    #[test]
    fn dsp_filters_each_channel_skips_nyquist_and_resets_on_format_change() {
        let mut params = DspParams::default();
        params.equalizer.enabled = true;
        params.equalizer.bands[5] = 6.0;
        params.equalizer.bands[9] = 6.0;
        let mut dsp = AudioDsp::default();
        dsp.configure(24_000, 2, &params);
        assert_eq!(dsp.filters.len(), 1);

        let mut impulse = [0.5, 0.0, 0.0, 0.0];
        dsp.process(&mut impulse);
        assert!(impulse[0] > 0.5);
        assert!(impulse[2].abs() > 0.01);
        assert_eq!(impulse[1], 0.0);
        assert_eq!(impulse[3], 0.0);

        dsp.configure(24_000, 2, &params);
        let mut tail = [0.0, 0.0];
        dsp.process(&mut tail);
        assert_ne!(tail[0], 0.0);
        assert_eq!(tail[1], 0.0);

        dsp.configure(48_000, 2, &params);
        assert_eq!(dsp.filters.len(), 2);
        let mut reset = [0.0; 4];
        dsp.process(&mut reset);
        assert_eq!(reset, [0.0; 4]);
    }
}
