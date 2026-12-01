use super::media::{
    is_lyrics_tag, local_media_path, parse_gain, parse_number, parse_year, MAX_LYRICS_BYTES,
};
use crate::domain::Track;
use std::borrow::Cow;
use std::fs::File;
use std::path::Path;
use symphonia::core::codecs::audio::AudioCodecParameters;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatReader, Track as MediaTrack, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{
    MetadataContainer, MetadataRevision, RawValue, StandardTag, Tag, Visual,
};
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
    open_format_with_size(path).map(|(format, _)| format)
}

fn open_format_with_size(path: &Path) -> Result<(Box<dyn FormatReader>, Option<u64>), String> {
    let file = local_media_path(path)
        .and_then(File::open)
        .map_err(|error| format!("Не удалось открыть локальный аудиофайл: {error}"))?;
    let size = file.metadata().ok().map(|metadata| metadata.len());
    let stream = MediaSourceStream::new(Box::new(file), Default::default());

    // Drive stores files under opaque names. Detect the format from its bytes.
    get_probe()
        .probe(&Hint::new(), stream, Default::default(), Default::default())
        .map(|format| (format, size))
        .map_err(|error| format!("Не удалось распознать аудиофайл: {error}"))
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
    let (mut format, file_size_bytes) = open_format_with_size(path).ok()?;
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
    let mut track = Track {
        id,
        codec: codec.into(),
        sample_rate_hz,
        bitrate_bps,
        bitrate_estimated: bitrate_bps.is_some(),
        bit_depth,
        channels,
        duration_secs: header_duration.or_else(|| positive(packet_secs)),
        file_size_bytes,
        ..Track::default()
    };
    read_tags(format.as_mut(), track_id, &mut track);
    if track.title.is_empty() {
        track.title = path
            .file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Без названия".into());
    }
    Some(track)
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

fn metadata_containers(
    revision: &MetadataRevision,
    track_id: u32,
) -> impl Iterator<Item = &MetadataContainer> {
    revision
        .per_track
        .iter()
        .filter(move |entry| entry.track_id == u64::from(track_id))
        .map(|entry| &entry.metadata)
        .chain(std::iter::once(&revision.media))
}

fn read_tags(format: &mut dyn FormatReader, track_id: u32, track: &mut Track) {
    let mut metadata = format.metadata();
    let mut original_year = None;
    while let Some(revision) = metadata.current() {
        for container in metadata_containers(revision, track_id) {
            track.has_artwork |= container
                .visuals
                .iter()
                .any(|visual| !visual.data.is_empty());
            for tag in &container.tags {
                apply_standard_tag(track, &mut original_year, tag);
                apply_raw_tag(track, &mut original_year, tag);
                track.has_lyrics |= lyrics_text(tag).is_some();
            }
        }
        if metadata.pop().is_none() {
            break;
        }
    }
    track.year = track.year.or(original_year);
}

fn apply_standard_tag(track: &mut Track, original_year: &mut Option<u32>, tag: &Tag) {
    use StandardTag::*;

    match &tag.std {
        Some(TrackTitle(value)) if track.title.is_empty() => track.title = value.trim().into(),
        Some(Artist(value)) if track.artist.is_none() => track.artist = tag_string(value),
        Some(Album(value)) if track.album.is_none() => track.album = tag_string(value),
        Some(AlbumArtist(value)) if track.album_artist.is_none() => {
            track.album_artist = tag_string(value)
        }
        Some(Genre(value)) if track.genre.is_none() => track.genre = tag_string(value),
        Some(TrackNumber(value)) if track.track_number.is_none() => {
            track.track_number = u32::try_from(*value).ok().filter(|number| *number > 0);
        }
        Some(DiscNumber(value)) if track.disc_number.is_none() => {
            track.disc_number = u32::try_from(*value).ok().filter(|number| *number > 0);
        }
        Some(RecordingDate(value) | ReleaseDate(value)) if track.year.is_none() => {
            track.year = parse_year(value);
        }
        Some(RecordingYear(value) | ReleaseYear(value)) if track.year.is_none() => {
            track.year = (1000..=2999).contains(value).then_some(u32::from(*value));
        }
        Some(OriginalRecordingDate(value) | OriginalReleaseDate(value))
            if original_year.is_none() =>
        {
            *original_year = parse_year(value);
        }
        Some(OriginalRecordingYear(value) | OriginalReleaseYear(value))
            if original_year.is_none() =>
        {
            *original_year = (1000..=2999).contains(value).then_some(u32::from(*value));
        }
        Some(ReplayGainTrackGain(value)) if track.replaygain_track_db.is_none() => {
            track.replaygain_track_db = parse_gain(value);
        }
        Some(ReplayGainAlbumGain(value)) if track.replaygain_album_db.is_none() => {
            track.replaygain_album_db = parse_gain(value);
        }
        _ => {}
    }
}

fn apply_raw_tag(track: &mut Track, original_year: &mut Option<u32>, tag: &Tag) {
    let text = || raw_text(&tag.raw.value).and_then(|text| tag_string(&text));
    let number = || raw_text(&tag.raw.value).and_then(|text| parse_number(&text));
    let year = || raw_text(&tag.raw.value).and_then(|text| parse_year(&text));
    let gain = || raw_text(&tag.raw.value).and_then(|text| parse_gain(&text));
    match custom_key(tag).to_ascii_lowercase().as_str() {
        "album_artist" | "albumartist" | "album artist" | "tpe2"
            if track.album_artist.is_none() =>
        {
            track.album_artist = text();
        }
        "track" | "tracknumber" | "trck" if track.track_number.is_none() => {
            track.track_number = number()
        }
        "disc" | "discnumber" | "tpos" if track.disc_number.is_none() => {
            track.disc_number = number()
        }
        "date" | "year" | "tdrc" | "tyer" if track.year.is_none() => track.year = year(),
        "originaldate" | "originalyear" if original_year.is_none() => *original_year = year(),
        "genre" if track.genre.is_none() => track.genre = text(),
        "replaygain_track_gain" if track.replaygain_track_db.is_none() => {
            track.replaygain_track_db = gain();
        }
        "replaygain_album_gain" if track.replaygain_album_db.is_none() => {
            track.replaygain_album_db = gain();
        }
        _ => {}
    }
}

fn custom_key(tag: &Tag) -> &str {
    if tag.raw.key.eq_ignore_ascii_case("TXXX") {
        if let Some(description) = tag
            .raw
            .sub_fields
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find_map(|field| match &field.value {
                RawValue::String(text) if field.field.eq_ignore_ascii_case("description") => {
                    Some(text.as_str())
                }
                _ => None,
            })
        {
            return description;
        }
    }
    tag.raw
        .key
        .strip_prefix("com.apple.iTunes:")
        .unwrap_or(&tag.raw.key)
}

fn raw_text(value: &RawValue) -> Option<Cow<'_, str>> {
    match value {
        RawValue::String(text) => Some(Cow::Borrowed(text)),
        RawValue::StringList(texts) => texts
            .iter()
            .find(|text| !text.trim().is_empty())
            .map(|text| Cow::Borrowed(text.as_str())),
        RawValue::UnsignedInt(_) | RawValue::SignedInt(_) | RawValue::Float(_) => {
            Some(Cow::Owned(value.to_string()))
        }
        _ => None,
    }
}

fn lyrics_text(tag: &Tag) -> Option<&str> {
    let text = match &tag.std {
        Some(StandardTag::Lyrics(text)) => text.as_str(),
        _ if is_lyrics_tag(custom_key(tag)) => match &tag.raw.value {
            RawValue::String(text) => text.as_str(),
            RawValue::StringList(texts) => texts.iter().find(|text| !text.trim().is_empty())?,
            _ => return None,
        },
        _ => return None,
    };
    let text = text.trim();
    (!text.is_empty()).then_some(text)
}

fn find_embedded<T>(path: &Path, find: impl Fn(&MetadataContainer) -> Option<T>) -> Option<T> {
    let mut format = open_format(path).ok()?;
    let track_id = audio_track(format.as_ref())?.0.id;
    let mut metadata = format.metadata();
    while let Some(revision) = metadata.current() {
        if let Some(found) = metadata_containers(revision, track_id).find_map(&find) {
            return Some(found);
        }
        if metadata.pop().is_none() {
            break;
        }
    }
    None
}

pub(super) fn extract_embedded_artwork(path: &Path) -> Result<Option<(String, Vec<u8>)>, String> {
    const MAX_ARTWORK_BYTES: usize = 512 * 1024;
    Ok(find_embedded(path, |container| {
        container.visuals.iter().find_map(|visual| {
            if visual.data.is_empty() || visual.data.len() > MAX_ARTWORK_BYTES {
                return None;
            }
            Some((artwork_mime(visual)?.into(), visual.data.to_vec()))
        })
    }))
}

fn artwork_mime(visual: &Visual) -> Option<&'static str> {
    let bytes = &visual.data;
    if bytes.starts_with(&[0xff, 0xd8]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        match visual.media_type.as_deref()?.to_ascii_lowercase().as_str() {
            "image/jpeg" | "image/jpg" => Some("image/jpeg"),
            "image/png" => Some("image/png"),
            "image/webp" => Some("image/webp"),
            _ => None,
        }
    }
}

pub(super) fn extract_embedded_lyrics(path: &Path) -> Result<Option<String>, String> {
    Ok(find_embedded(path, |container| {
        container
            .tags
            .iter()
            .filter_map(lyrics_text)
            .find(|text| text.len() <= MAX_LYRICS_BYTES)
            .map(str::to_owned)
    }))
}

fn tag_string(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}
