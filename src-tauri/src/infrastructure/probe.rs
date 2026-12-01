use crate::domain::Track;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PROBE_FIELDS: &str = concat!(
    "stream=codec_name,codec_type,sample_rate,bit_rate,bits_per_raw_sample,bits_per_sample,channels,duration:",
    "stream_disposition=attached_pic:stream_tags=title,artist,album:format=duration,bit_rate:format_tags=title,artist,album"
);

pub struct Probe {
    program: &'static str,
    protocol: &'static str,
}

impl Probe {
    pub fn discover() -> Result<Self, String> {
        for &program in FFPROBE_PATHS {
            let output = match command(program)
                .args(["-v", "error", "-protocols"])
                .output()
            {
                Ok(output) => output,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("Не удалось запустить {program}: {e}")),
            };
            let protocols = String::from_utf8_lossy(&output.stdout);
            let inputs = protocols.split("Output:").next().unwrap_or_default();
            for protocol in ["fd", "handle"] {
                if output.status.success() && inputs.lines().any(|line| line.trim() == protocol) {
                    return Ok(Self { program, protocol });
                }
            }
            return Err(
                "Обновите FFmpeg: для чтения локального файла ffprobe нужен вход fd или handle."
                    .into(),
            );
        }
        Err("Не найден ffprobe. Установите FFmpeg и добавьте ffprobe в PATH.".into())
    }

    // A seekable input handle lets FFmpeg identify the container freely while
    // keeping other files and network protocols unavailable to the demuxer.
    fn input(&self, file: File, options: &[&str]) -> Command {
        let mut cmd = command(self.program);
        cmd.stdin(file)
            .args(["-v", "error", "-protocol_whitelist", self.protocol])
            .args(options)
            .args(["-i", &format!("{}:", self.protocol)]);
        cmd
    }

    pub fn read(&self, path: &Path, id: String) -> Result<Option<Track>, String> {
        let Ok(file) = local_media_path(path).and_then(File::open) else {
            return Ok(None);
        };
        let output = self
            .input(file, &["-show_entries", PROBE_FIELDS, "-of", "json"])
            .output()
            .map_err(|e| format!("Не удалось запустить ffprobe: {e}"))?;
        if !output.status.success() {
            return Ok(None);
        }
        let info: ProbeOutput = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("Некорректный ответ ffprobe: {e}"))?;
        let Some(mut track) = info.into_track(path, id) else {
            return Ok(None);
        };
        // Album art can dwarf the music in a short lossless track. When the
        // container average is misleading, count bytes of audio packets only.
        if track.bitrate_bps.is_none() || track.duration_secs.is_none() {
            if let Some((bytes, span)) = self.audio_packets(path) {
                track.duration_secs = track.duration_secs.or(span);
                if track.bitrate_bps.is_none() {
                    track.bitrate_bps = track
                        .duration_secs
                        .map(|seconds| (bytes as f64 * 8.0 / seconds).round() as u64);
                    track.bitrate_estimated = track.bitrate_bps.is_some();
                }
            }
        }
        Ok(Some(track))
    }

    fn audio_packets(&self, path: &Path) -> Option<(u64, Option<f64>)> {
        let mut child = self
            .input(
                local_media_path(path).and_then(File::open).ok()?,
                &[
                    "-select_streams",
                    "a:0",
                    "-show_entries",
                    "packet=pts_time,duration_time,size",
                    "-of",
                    "compact=p=0",
                ],
            )
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        let mut bytes = 0u64;
        let mut start = f64::INFINITY;
        let mut end = f64::NEG_INFINITY;
        let mut valid = true;
        for line in BufReader::new(child.stdout.take()?).lines() {
            let Ok(line) = line else {
                valid = false;
                break;
            };
            let mut pts = None;
            let mut duration = 0.0;
            for field in line.split('|') {
                if let Some(value) = field.strip_prefix("size=") {
                    bytes += value.parse::<u64>().unwrap_or(0);
                } else if let Some(value) = field.strip_prefix("pts_time=") {
                    pts = value.parse::<f64>().ok();
                } else if let Some(value) = field.strip_prefix("duration_time=") {
                    duration = value.parse::<f64>().unwrap_or_default();
                }
            }
            if let Some(pts) = pts {
                start = start.min(pts);
                end = end.max(pts + duration);
            }
        }
        let success = child.wait().ok()?.success();
        let span = end - start;
        (valid && success && bytes > 0)
            .then_some((bytes, (span.is_finite() && span > 0.0).then_some(span)))
    }
}

pub(super) fn local_media_path(path: &Path) -> io::Result<PathBuf> {
    let path = super::local_files::canonical_local(path)?;
    if !path.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Требуется обычный файл.",
        ));
    }
    Ok(path)
}

#[cfg(target_os = "macos")]
const FFPROBE_PATHS: &[&str] = &[
    "ffprobe",
    "/opt/homebrew/bin/ffprobe",
    "/usr/local/bin/ffprobe",
    "/opt/local/bin/ffprobe",
];
#[cfg(target_os = "linux")]
const FFPROBE_PATHS: &[&str] = &["ffprobe", "/usr/bin/ffprobe", "/usr/local/bin/ffprobe"];
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const FFPROBE_PATHS: &[&str] = &["ffprobe"];

fn command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null()).env_remove("FFREPORT");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

type Tags = BTreeMap<String, String>;

#[derive(Deserialize)]
struct ProbeOutput {
    #[serde(default)]
    streams: Vec<Stream>,
    #[serde(default)]
    format: Format,
}

#[derive(Default, Deserialize)]
struct Format {
    duration: Option<Value>,
    bit_rate: Option<Value>,
    #[serde(default)]
    tags: Tags,
}

#[derive(Deserialize)]
struct Stream {
    codec_name: Option<String>,
    codec_type: Option<String>,
    sample_rate: Option<Value>,
    bit_rate: Option<Value>,
    bits_per_raw_sample: Option<Value>,
    bits_per_sample: Option<Value>,
    channels: Option<Value>,
    duration: Option<Value>,
    #[serde(default)]
    disposition: Disposition,
    #[serde(default)]
    tags: Tags,
}

#[derive(Default, Deserialize)]
struct Disposition {
    #[serde(default)]
    attached_pic: u8,
}

impl ProbeOutput {
    fn into_track(self, path: &Path, id: String) -> Option<Track> {
        if self.streams.iter().any(|stream| {
            stream.codec_type.as_deref() == Some("video") && stream.disposition.attached_pic == 0
        }) {
            return None;
        }
        let stream = self
            .streams
            .iter()
            .find(|stream| stream.codec_type.as_deref() == Some("audio"))?;
        let codec = stream
            .codec_name
            .as_deref()
            .filter(|codec| !matches!(*codec, "" | "unknown" | "none"))?;
        let duration_secs = read_duration(stream.duration.as_ref()).or_else(|| {
            self.streams
                .iter()
                .all(|s| std::ptr::eq(s, stream) || s.disposition.attached_pic != 0)
                .then(|| read_duration(self.format.duration.as_ref()))
                .flatten()
        });
        let stream_bitrate = read_integer::<u64>(stream.bit_rate.as_ref());
        // Container averages can include an arbitrarily large cover or another stream.
        let format_bitrate = (self.streams.len() == 1 && duration_secs.is_some())
            .then(|| read_integer(self.format.bit_rate.as_ref()))
            .flatten();
        let read_tag = |name: &str| {
            tag(&self.format.tags, name)
                .or_else(|| tag(&stream.tags, name))
                .map(str::to_owned)
        };
        let title = read_tag("title")
            .or_else(|| {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| id.clone());
        Some(Track {
            id,
            title,
            artist: read_tag("artist"),
            album: read_tag("album"),
            codec: codec.into(),
            sample_rate_hz: read_integer(stream.sample_rate.as_ref()),
            bitrate_bps: stream_bitrate.or(format_bitrate),
            bitrate_estimated: (stream_bitrate.is_none() && format_bitrate.is_some())
                || (codec == "mp3" && stream_bitrate.is_some()),
            bit_depth: bit_depth(codec, stream),
            channels: read_integer(stream.channels.as_ref()),
            duration_secs,
        })
    }
}

fn tag<'a>(tags: &'a Tags, name: &str) -> Option<&'a str> {
    tags.iter().find_map(|(key, value)| {
        let value = value.trim();
        (key.eq_ignore_ascii_case(name) && !value.is_empty()).then_some(value)
    })
}

fn read_integer<T: TryFrom<u64>>(value: Option<&Value>) -> Option<T> {
    let value = value?;
    let number = value.as_u64().or_else(|| value.as_str()?.parse().ok())?;
    (number > 0).then(|| T::try_from(number).ok()).flatten()
}

fn read_duration(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    let number = value.as_f64().or_else(|| value.as_str()?.parse().ok())?;
    (number.is_finite() && number > 0.0).then_some(number)
}

fn bit_depth(codec: &str, stream: &Stream) -> Option<u16> {
    let uncompressed_pcm = codec.starts_with("pcm_")
        && !matches!(codec, "pcm_alaw" | "pcm_mulaw" | "pcm_vidc" | "pcm_sga");
    let lossless = matches!(
        codec,
        "alac"
            | "ape"
            | "flac"
            | "mlp"
            | "mp4als"
            | "shorten"
            | "tak"
            | "truehd"
            | "tta"
            | "wavpack"
            | "wmalossless"
    );
    if !uncompressed_pcm && !lossless {
        return None;
    }
    read_integer(stream.bits_per_raw_sample.as_ref())
        .or_else(|| read_integer(stream.bits_per_sample.as_ref()))
        .filter(|bits| *bits <= 64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(json: &str) -> Option<Track> {
        let output: ProbeOutput = serde_json::from_str(json).unwrap();
        output.into_track(Path::new("file.name"), "relative/file.name".into())
    }

    #[test]
    fn reads_source_metadata_with_cover_art() {
        let track = track(
            r#"{
            "streams": [
                {"codec_type":"video","codec_name":"mjpeg","disposition":{"attached_pic":1}},
                {"codec_type":"audio","codec_name":"flac","sample_rate":"96000","channels":2,
                 "bit_rate":"900000","bits_per_raw_sample":"24","bits_per_sample":32,
                 "duration":"120.5","tags":{"ARTIST":" Listener "}}
            ],
            "format":{"bit_rate":"1100000","duration":"121","tags":{"TITLE":" Piece ","ALBUM":" Sessions "}}
        }"#,
        )
        .unwrap();
        assert_eq!(track.id, "relative/file.name");
        assert_eq!(track.title, "Piece");
        assert_eq!(track.artist.as_deref(), Some("Listener"));
        assert_eq!(track.album.as_deref(), Some("Sessions"));
        assert_eq!(track.codec, "flac");
        assert_eq!(track.sample_rate_hz, Some(96_000));
        assert_eq!(track.channels, Some(2));
        assert_eq!(track.bit_depth, Some(24));
        assert_eq!(track.bitrate_bps, Some(900_000));
        assert!(!track.bitrate_estimated);
        assert_eq!(track.duration_secs, Some(120.5));
    }

    #[test]
    fn estimates_single_stream_bitrate_without_inventing_lossy_bit_depth() {
        let track = track(
            r#"{
            "streams":[{"codec_type":"audio","codec_name":"opus","sample_rate":"48000",
                       "bits_per_raw_sample":"16","bits_per_sample":32}],
            "format":{"duration":"2.5","bit_rate":"123456"}
        }"#,
        )
        .unwrap();
        assert_eq!(track.title, "file");
        assert_eq!(track.bit_depth, None);
        assert_eq!(track.bitrate_bps, Some(123_456));
        assert!(track.bitrate_estimated);
    }

    #[test]
    fn ignores_cover_art_bitrate_and_skips_timed_video() {
        let with_cover = track(
            r#"{
            "streams":[{"codec_type":"audio","codec_name":"flac"},
                       {"codec_type":"video","disposition":{"attached_pic":1}}],
            "format":{"duration":"8","bit_rate":"8000000"}
        }"#,
        )
        .unwrap();
        assert_eq!(with_cover.bitrate_bps, None);
        assert!(!with_cover.bitrate_estimated);
        assert!(track(
            r#"{
            "streams":[{"codec_type":"audio","codec_name":"flac"},{"codec_type":"video"}]
        }"#
        )
        .is_none());
    }
}
