use super::local_files;
use crate::domain::Track;
use std::fs::File;
use std::io;
use std::path::Path;
use symphonia::core::codecs::audio::AudioCodecParameters;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatReader, Track as MediaTrack, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{StandardTag, Tag};
use symphonia::core::units::Duration;
use symphonia::default::{get_codecs, get_probe};

pub struct Probe;

impl Probe {
    pub fn discover() -> Result<Self, String> {
        Ok(Self)
    }

    pub fn read(&self, path: &Path, id: String) -> Result<Option<Track>, String> {
        Ok(read_track(path, id))
    }
}

pub(super) fn open_format(path: &Path) -> Result<Box<dyn FormatReader>, String> {
    let path = local_files::canonical_local(path)
        .map_err(|error| format!("Не удалось открыть локальный аудиофайл: {error}"))?;
    let file = open_regular_file(&path)
        .map_err(|error| format!("Не удалось открыть локальный аудиофайл: {error}"))?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());

    // Drive stores files under opaque names. Detect the format from its bytes.
    get_probe()
        .probe(&Hint::new(), stream, Default::default(), Default::default())
        .map_err(|error| format!("Не удалось распознать аудиофайл: {error}"))
}

fn open_regular_file(path: &Path) -> io::Result<File> {
    if !path.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Требуется обычный файл.",
        ));
    }
    File::open(path)
}

pub(super) fn audio_track(
    format: &dyn FormatReader,
) -> Option<(&MediaTrack, &AudioCodecParameters)> {
    // Attached cover images are metadata, while timed video is a separate track.
    if format.first_track(TrackType::Video).is_some() {
        return None;
    }
    let track = format.default_track(TrackType::Audio)?;
    Some((track, track.codec_params.as_ref()?.audio()?))
}

pub(super) fn duration_secs(track: &MediaTrack, sample_rate: Option<u32>) -> Option<f64> {
    track
        .time_base
        .zip(track.duration)
        .and_then(|(base, duration)| base.calc_duration(duration))
        .and_then(|time| positive(time.as_secs_f64()))
        .or_else(|| {
            let rate = sample_rate.filter(|rate| *rate > 0)?;
            positive(track.num_frames? as f64 / f64::from(rate))
        })
}

fn read_track(path: &Path, id: String) -> Option<Track> {
    let mut format = open_format(path).ok()?;
    let (media_track, parameters) = audio_track(format.as_ref())?;
    // Check the decoder can be initialized for this specific file and codec profile.
    let decoder = get_codecs()
        .make_audio_decoder(parameters, &Default::default())
        .ok()?;
    let codec = decoder.codec_info().short_name;
    let parameters = decoder.codec_params();
    let sample_rate_hz = parameters.sample_rate.filter(|rate| *rate > 0);
    let channels = parameters
        .channels
        .as_ref()
        .and_then(|channels| u16::try_from(channels.count()).ok())
        .filter(|channels| *channels > 0);
    let bit_depth = source_bit_depth(codec, parameters);
    let header_duration = duration_secs(media_track, sample_rate_hz);
    let track_id = media_track.id;
    let time_base = media_track.time_base;

    // Estimate bitrate from the selected stream's packets. With a header
    // duration, sample just the beginning so scanning a library stays cheap.
    let mut packet_count = 0;
    let mut packet_bytes = 0u64;
    let mut packet_secs = 0.0;
    let mut untrimmed_bytes = 0u64;
    let mut untrimmed_secs = 0.0;
    while let Some(packet) = format.next_packet().ok()? {
        if packet.track_id != track_id {
            continue;
        }
        packet_count += 1;
        let bytes = packet.data.len() as u64;
        packet_bytes = packet_bytes.saturating_add(bytes);
        let seconds = time_base
            .and_then(|base| base.calc_duration(packet.dur))
            .map_or(0.0, |time| time.as_secs_f64());
        packet_secs += seconds;
        // Encoder delay and padding affect edge packets. Prefer the payload
        // rate of complete packets whenever one is available.
        if packet.trim_start == Duration::ZERO && packet.trim_end == Duration::ZERO {
            untrimmed_bytes = untrimmed_bytes.saturating_add(bytes);
            untrimmed_secs += seconds;
        }

        if header_duration.is_some() && (packet_secs >= 4.0 || packet_count >= 512) {
            break;
        }
    }
    if packet_bytes == 0 {
        return None;
    }
    let bitrate_bps = positive(untrimmed_secs)
        .map(|seconds| untrimmed_bytes as f64 * 8.0 / seconds)
        .or_else(|| positive(packet_secs).map(|seconds| packet_bytes as f64 * 8.0 / seconds))
        .map(|rate| rate.round() as u64)
        .filter(|rate| *rate > 0);
    let tags = read_tags(format.as_mut(), track_id);

    Some(Track {
        id,
        title: tags.title.unwrap_or_else(|| {
            path.file_stem()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Без названия".into())
        }),
        artist: tags.artist,
        album: tags.album,
        codec: codec.into(),
        sample_rate_hz,
        bitrate_bps,
        bitrate_estimated: bitrate_bps.is_some(),
        bit_depth,
        channels,
        duration_secs: header_duration.or_else(|| positive(packet_secs)),
    })
}

fn source_bit_depth(codec: &str, parameters: &AudioCodecParameters) -> Option<u16> {
    let linear_pcm = codec.starts_with("pcm_") && !matches!(codec, "pcm_alaw" | "pcm_mulaw");
    if linear_pcm || matches!(codec, "flac" | "alac") {
        let alac_depth = if codec == "alac" {
            parameters.extra_data.as_deref().and_then(alac_bit_depth)
        } else {
            None
        };
        alac_depth
            .or(parameters.bits_per_sample)
            .or(parameters.bits_per_coded_sample)
            .filter(|bits| (1..=64).contains(bits))
            .map(|bits| bits as u16)
    } else {
        None
    }
}

fn alac_bit_depth(mut config: &[u8]) -> Option<u32> {
    // An ALAC configuration may follow QuickTime frma/alac atom headers.
    // The decoder has already validated this cookie.
    for atom in [b"frma", b"alac"] {
        if config.get(4..8) == Some(atom.as_slice()) {
            config = config.get(12..)?;
        }
    }
    // ALACSpecificConfig starts with frameLength (u32), version, then bitDepth.
    config.get(5).copied().map(u32::from)
}

fn positive(seconds: f64) -> Option<f64> {
    (seconds.is_finite() && seconds > 0.0).then_some(seconds)
}

#[derive(Default)]
struct Tags {
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
}

fn read_tags(format: &mut dyn FormatReader, track_id: u32) -> Tags {
    let mut metadata = format.metadata();
    let mut result = Tags::default();
    while let Some(revision) = metadata.current() {
        let tags = revision
            .per_track
            .iter()
            .filter(|entry| entry.track_id == u64::from(track_id))
            .flat_map(|entry| &entry.metadata.tags)
            .chain(&revision.media.tags);
        for Tag { std, .. } in tags {
            match std {
                Some(StandardTag::TrackTitle(value)) if result.title.is_none() => {
                    result.title = trimmed(value.as_str());
                }
                Some(StandardTag::Artist(value)) if result.artist.is_none() => {
                    result.artist = trimmed(value.as_str());
                }
                Some(StandardTag::Album(value)) if result.album.is_none() => {
                    result.album = trimmed(value.as_str());
                }
                _ => {}
            }
        }
        if (result.title.is_some() && result.artist.is_some() && result.album.is_some())
            || metadata.pop().is_none()
        {
            break;
        }
    }
    result
}

fn trimmed(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}
