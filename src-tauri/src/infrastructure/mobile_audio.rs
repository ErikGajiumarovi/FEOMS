use super::probe::{audio_track, duration_secs, open_format};
use crate::application::ports::Audio;
use crate::domain::{Phase, Playback};
use rodio::{
    ChannelCount, DeviceSinkBuilder, DeviceSinkError, MixerDeviceSink, Player, SampleRate, Source,
};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use symphonia::core::codecs::audio::AudioDecoder;
use symphonia::core::formats::FormatReader;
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
    SetPaused(bool),
    Stop,
    State,
}

struct Request {
    action: Action,
    reply: Sender<(Playback, Result<(), String>)>,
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

    fn request(&mut self, action: Action) -> Result<(), String> {
        let Some(worker) = &self.worker else {
            return Ok(());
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
    }

    fn pause(&mut self) -> Result<(), String> {
        self.request(Action::SetPaused(true))
    }

    fn resume(&mut self) -> Result<(), String> {
        self.request(Action::SetPaused(false))
    }

    fn stop(&mut self) -> Result<(), String> {
        self.request(Action::Stop)?;
        self.playback = Playback::default();
        Ok(())
    }

    fn state(&mut self) -> Playback {
        let _ = self.request(Action::State);
        self.playback.clone()
    }
}

#[derive(Default)]
struct Output {
    active: Option<PlayingTrack>,
    playback: Playback,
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
                Action::Play { id, path } => self.play(id, &path),
                Action::SetPaused(paused) => {
                    self.set_paused(paused);
                    Ok(())
                }
                Action::Stop => {
                    self.active = None;
                    self.playback = Playback::default();
                    Ok(())
                }
                Action::State => Ok(()),
            };
            let _ = request.reply.send((self.playback.clone(), result));
        }
    }

    fn play(&mut self, id: String, path: &Path) -> Result<(), String> {
        self.active = None;
        self.playback = Playback {
            track_id: Some(id),
            ..Playback::default()
        };
        match PlayingTrack::open(path) {
            Ok(track) => {
                self.active = Some(track);
                self.playback.phase = Phase::Playing;
                Ok(())
            }
            Err(error) => Err(self.fail(error)),
        }
    }

    fn fail(&mut self, error: String) -> String {
        self.active = None;
        self.playback.phase = Phase::Error;
        self.playback.error = Some(error.clone());
        error
    }

    fn refresh(&mut self) {
        let Some(active) = &mut self.active else {
            return;
        };
        if let Some(finished) = active.finished {
            if finished.elapsed() >= OUTPUT_DRAIN {
                self.active = None;
            }
            return;
        }
        let ended = active.player.empty();
        if let Ok(error) = active.errors.try_recv() {
            self.fail(error);
        } else if ended {
            // The mixer has consumed the source. Give output already queued
            // by the platform a chance to play before closing the device.
            active.finished = Some(Instant::now());
            self.playback = Playback::default();
        } else if self.playback.phase == Phase::Playing {
            let position = active.player.get_pos();
            self.playback.position_secs = active
                .duration
                .map_or(position, |end| position.min(end))
                .as_secs_f64();
        }
    }

    fn set_paused(&mut self, paused: bool) {
        if let Some(active) = &self.active {
            if active.finished.is_none() {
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
}

struct PlayingTrack {
    player: Player,
    _sink: MixerDeviceSink,
    errors: Receiver<String>,
    duration: Option<Duration>,
    finished: Option<Instant>,
}

impl PlayingTrack {
    fn open(path: &Path) -> Result<Self, String> {
        let (report_error, errors) = mpsc::sync_channel(1);
        let source = DecodedAudio::open(path, report_error.clone())?;
        let output_error = |error: DeviceSinkError| {
            let detail = error.source().unwrap_or(&error);
            format!("Не удалось открыть устройство вывода звука: {detail}")
        };
        let mut sink = DeviceSinkBuilder::from_default_device()
            .map_err(output_error)?
            .with_error_callback(move |error| {
                let _ = report_error.try_send(format!("Ошибка устройства вывода звука: {error}"));
            })
            .open_sink_or_fallback()
            .map_err(output_error)?;
        sink.log_on_drop(false);
        if let Ok(error) = errors.try_recv() {
            return Err(error);
        }

        let duration = source.total_duration();
        let player = Player::connect_new(sink.mixer());
        player.append(source);
        Ok(Self {
            player,
            _sink: sink,
            errors,
            duration,
            finished: None,
        })
    }
}

// Rodio pulls interleaved PCM from Symphonia a packet at a time. The decoded
// buffer is reused for the entire file.
struct DecodedAudio {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    duration: Option<Duration>,
    spec: Option<(ChannelCount, SampleRate)>,
    samples: Vec<f32>,
    next_sample: usize,
    finished: bool,
    errors: SyncSender<String>,
}

impl DecodedAudio {
    fn open(path: &Path, errors: SyncSender<String>) -> Result<Self, String> {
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
            format,
            decoder,
            track_id,
            duration,
            spec: None,
            samples: Vec::new(),
            next_sample: 0,
            finished: false,
            errors,
        };
        if !source.decode_packet()? {
            return Err("В аудиофайле нет отсчётов для воспроизведения.".into());
        }
        Ok(source)
    }

    fn decode_packet(&mut self) -> Result<bool, String> {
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
            return Ok(true);
        }
        Ok(false)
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
                Ok(true) => {}
                result => {
                    self.finished = true;
                    if let Err(error) = result {
                        let _ = self.errors.try_send(error);
                    }
                    return None;
                }
            }
        }
        let sample = self.samples[self.next_sample];
        self.next_sample += 1;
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
