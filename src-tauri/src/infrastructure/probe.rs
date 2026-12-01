pub(super) use super::media::local_media_path;
use super::media::{is_lyrics_tag, parse_gain, parse_number, parse_year, MAX_LYRICS_BYTES};
use crate::domain::Track;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const PROBE_FIELDS: &str = concat!(
    "stream=codec_name,codec_type,sample_rate,bit_rate,bits_per_raw_sample,bits_per_sample,channels,duration:",
    "stream_disposition=attached_pic:stream_tags:format=duration,bit_rate,size:format_tags"
);
const PROBE_CORE_FIELDS: &str = concat!(
    "stream=codec_name,codec_type,sample_rate,bit_rate,bits_per_raw_sample,bits_per_sample,channels,duration:",
    "stream_disposition=attached_pic:format=duration,bit_rate,size:",
    "stream_tags=title,artist,album,album_artist,albumartist,TPE2,track,tracknumber,disc,discnumber,date,year,originaldate,genre,replaygain_track_gain,replaygain_album_gain:",
    "format_tags=title,artist,album,album_artist,albumartist,TPE2,track,tracknumber,disc,discnumber,date,year,originaldate,genre,replaygain_track_gain,replaygain_album_gain"
);
const PROBE_STREAM_FIELDS: &str = concat!(
    "stream=codec_name,codec_type,sample_rate,bit_rate,bits_per_raw_sample,bits_per_sample,channels,duration:",
    "stream_disposition=attached_pic:format=duration,bit_rate,size"
);
const PROBE_OUTPUT_LIMIT: usize = 2 * 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const PACKET_OUTPUT_LIMIT: usize = 16 * 1024 * 1024;

pub struct Probe(SeekableTool);

pub(super) struct SeekableTool {
    program: &'static str,
    protocol: &'static str,
}

impl SeekableTool {
    pub(super) fn discover(name: &str, paths: &[&'static str]) -> Result<Self, String> {
        let mut error = format!("Не найден {name}. Установите FFmpeg и добавьте {name} в PATH.");
        for &program in paths {
            let mut cmd = command(program);
            cmd.args(["-v", "error", "-protocols"]);
            let output = match bounded_output(cmd, 16 * 1024, Duration::from_secs(2)) {
                Ok(output) => output,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    error = format!("Не удалось запустить {program}: {e}");
                    continue;
                }
            };
            let protocols = String::from_utf8_lossy(output.as_deref().unwrap_or_default());
            let inputs = protocols.split("Output:").next().unwrap_or_default();
            for protocol in ["fd", "handle"] {
                if inputs.lines().any(|line| line.trim() == protocol) {
                    return Ok(Self { program, protocol });
                }
            }
            error = format!(
                "Обновите FFmpeg: для чтения локального файла {name} нужен вход fd или handle."
            );
        }
        Err(error)
    }

    // A seekable input handle lets FFmpeg identify the container freely while
    // keeping other files and network protocols unavailable to the demuxer.
    pub(super) fn input(&self, file: File, options: &[&str]) -> Command {
        let mut cmd = self.command();
        cmd.stdin(file)
            .args(["-v", "error", "-protocol_whitelist", self.protocol])
            .args(options)
            .args(["-i", &format!("{}:", self.protocol)]);
        cmd
    }

    pub(super) fn command(&self) -> Command {
        command(self.program)
    }
}

impl Probe {
    pub fn discover() -> Result<Self, String> {
        SeekableTool::discover("ffprobe", FFPROBE_PATHS).map(Self)
    }

    pub fn read(&self, path: &Path, id: String) -> Result<Option<Track>, String> {
        let Ok(resolved) = local_media_path(path) else {
            return Ok(None);
        };
        let Ok(file) = File::open(&resolved) else {
            return Ok(None);
        };
        let file_size_bytes = file.metadata().ok().map(|metadata| metadata.len());
        let mut info = None;
        let mut initial_file = Some(file);
        // Even a core tag such as a title can exceed the limit. The last query
        // omits tags entirely so oversized strings do not hide playable audio.
        for fields in [PROBE_FIELDS, PROBE_CORE_FIELDS, PROBE_STREAM_FIELDS] {
            let file = match initial_file
                .take()
                .map_or_else(|| File::open(&resolved), Ok)
            {
                Ok(file) => file,
                Err(_) => return Ok(None),
            };
            let cmd = self
                .0
                .input(file, &["-show_entries", fields, "-of", "json"]);
            let Some(output) = bounded_output(cmd, PROBE_OUTPUT_LIMIT, PROBE_TIMEOUT)
                .map_err(|e| format!("Не удалось запустить ffprobe: {e}"))?
            else {
                continue;
            };
            match serde_json::from_slice::<ProbeOutput>(&output) {
                Ok(parsed) => {
                    info = Some(parsed);
                    break;
                }
                Err(error) if fields == PROBE_STREAM_FIELDS => {
                    return Err(format!("Некорректный ответ ffprobe: {error}"));
                }
                Err(_) => {}
            }
        }
        let Some(info) = info else {
            return Ok(None);
        };
        let Some(mut track) = info.into_track(path, id) else {
            return Ok(None);
        };
        track.file_size_bytes = file_size_bytes.or(track.file_size_bytes);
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
        let cmd = self.0.input(
            local_media_path(path).and_then(File::open).ok()?,
            &[
                "-select_streams",
                "a:0",
                "-show_entries",
                "packet=pts_time,duration_time,size",
                "-of",
                "compact=p=0",
            ],
        );
        let output = bounded_output(cmd, PACKET_OUTPUT_LIMIT, PROBE_TIMEOUT).ok()??;
        let packets = std::str::from_utf8(&output).ok()?;
        let mut bytes = 0u64;
        let mut start = f64::INFINITY;
        let mut end = f64::NEG_INFINITY;
        for line in packets.lines() {
            let mut pts = None;
            let mut duration = 0.0;
            for field in line.split('|') {
                if let Some(value) = field.strip_prefix("size=") {
                    bytes = bytes.checked_add(value.parse::<u64>().unwrap_or(0))?;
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
        let span = end - start;
        (bytes > 0).then_some((bytes, (span.is_finite() && span > 0.0).then_some(span)))
    }
}

pub(super) fn read_embedded_lyrics(path: &Path) -> Result<Option<String>, String> {
    let Ok(probe) = Probe::discover() else {
        return Ok(None);
    };
    let file = local_media_path(path)
        .and_then(File::open)
        .map_err(|e| e.to_string())?;
    let cmd = probe.0.input(
        file,
        &["-show_entries", "stream_tags:format_tags", "-of", "json"],
    );
    let Some(output) = bounded_output(cmd, 4 * 1024 * 1024, Duration::from_secs(8))
        .map_err(|e| format!("Не удалось прочитать текст из аудиофайла: {e}"))?
    else {
        return Ok(None);
    };
    let info: ProbeOutput =
        serde_json::from_slice(&output).map_err(|e| format!("Некорректный ответ ffprobe: {e}"))?;
    let lyrics = info
        .lyrics()
        .find(|text| text.len() <= MAX_LYRICS_BYTES)
        .map(str::to_owned);
    Ok(lyrics)
}

pub(super) fn bounded_output(
    mut cmd: Command,
    limit: usize,
    timeout: Duration,
) -> io::Result<Option<Vec<u8>>> {
    let deadline = Instant::now() + timeout;
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let stdout = child.stdout.take().expect("stdout was piped");
    let (send, receive) = mpsc::sync_channel(1);
    let result = (|| {
        // Draining the pipe in parallel lets us enforce the deadline even if the
        // process stops writing, or closes stdout without exiting.
        thread::Builder::new().spawn(move || {
            let mut bytes = Vec::new();
            let read = stdout.take(limit as u64 + 1).read_to_end(&mut bytes);
            let _ = send.send(read.map(|_| bytes));
        })?;
        let Ok(bytes) = receive.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        else {
            return Ok(None);
        };
        let bytes = bytes?;
        if bytes.len() > limit {
            return Ok(None);
        }
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status.success().then_some(bytes));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    })();
    if !matches!(result, Ok(Some(_))) {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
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
    size: Option<Value>,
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
    fn lyrics(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.format.tags)
            .chain(self.streams.iter().map(|stream| &stream.tags))
            .flat_map(Tags::iter)
            .filter_map(|(key, value)| {
                let value = value.trim();
                (!value.is_empty() && is_lyrics_tag(key)).then_some(value)
            })
    }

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
        let tags = [&self.format.tags, &stream.tags];
        let read_text = |names: &[&str]| read_tag(tags, names, |value| Some(value.to_owned()));
        let title = read_text(&["title"])
            .or_else(|| {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| id.clone());
        Some(Track {
            id,
            title,
            artist: read_text(&["artist"]),
            album: read_text(&["album"]),
            codec: codec.into(),
            sample_rate_hz: read_integer(stream.sample_rate.as_ref()),
            bitrate_bps: stream_bitrate.or(format_bitrate),
            bitrate_estimated: (stream_bitrate.is_none() && format_bitrate.is_some())
                || (codec == "mp3" && stream_bitrate.is_some()),
            bit_depth: bit_depth(codec, stream),
            channels: read_integer(stream.channels.as_ref()),
            duration_secs,
            album_artist: read_text(&["album_artist", "albumartist", "TPE2"]),
            track_number: read_tag(tags, &["track", "tracknumber"], parse_number),
            disc_number: read_tag(tags, &["disc", "discnumber"], parse_number),
            year: read_tag(tags, &["date", "year", "originaldate"], parse_year),
            genre: read_text(&["genre"]),
            replaygain_track_db: read_tag(tags, &["replaygain_track_gain"], parse_gain),
            replaygain_album_db: read_tag(tags, &["replaygain_album_gain"], parse_gain),
            has_artwork: self
                .streams
                .iter()
                .any(|stream| stream.disposition.attached_pic != 0),
            has_lyrics: self.lyrics().next().is_some(),
            file_size_bytes: read_integer(self.format.size.as_ref()),
        })
    }
}

fn read_tag<'a, T>(
    sources: [&'a Tags; 2],
    names: &[&str],
    parse: impl Fn(&'a str) -> Option<T>,
) -> Option<T> {
    sources.into_iter().find_map(|tags| {
        names
            .iter()
            .find_map(|name| tag(tags, name).and_then(&parse))
    })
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
    fn reads_extended_tags_across_format_and_streams() {
        let track = track(
            r#"{
            "streams":[{"codec_type":"audio","codec_name":"flac","tags":{
                "TrackNumber":"3/12","discnumber":"2/2","REPLAYGAIN_ALBUM_GAIN":"+1.25 dB"
            }},{"codec_type":"video","disposition":{"attached_pic":1},"tags":{
                "Lyrics:eng":"[00:01]Words"
            }}],
            "format":{"size":"1200000","tags":{
                "TPE2":" Ensemble ","track":"invalid","date":"2023-11-04","GENRE":"Ambient",
                "REPLAYGAIN_TRACK_GAIN":"-6.5 dB","lyrics":"  "
            }}
        }"#,
        )
        .unwrap();
        assert_eq!(track.album_artist.as_deref(), Some("Ensemble"));
        assert_eq!(track.track_number, Some(3));
        assert_eq!(track.disc_number, Some(2));
        assert_eq!(track.year, Some(2023));
        assert_eq!(track.genre.as_deref(), Some("Ambient"));
        assert_eq!(track.replaygain_track_db, Some(-6.5));
        assert_eq!(track.replaygain_album_db, Some(1.25));
        assert!(track.has_artwork);
        assert!(track.has_lyrics);
        assert_eq!(track.file_size_bytes, Some(1_200_000));
    }

    #[test]
    fn validates_numeric_tags_and_ignores_blank_lyrics() {
        let track = track(
            r#"{
            "streams":[{"codec_type":"audio","codec_name":"mp3"}],
            "format":{"tags":{
                "albumartist":"Ensemble","track":"0/12","disc":"-2/2","date":"20230-11",
                "year":"0999","originaldate":"1998","REPLAYGAIN_TRACK_GAIN":"NaN dB",
                "REPLAYGAIN_ALBUM_GAIN":"-42 DB","USLT":"\n ","LYRICIST":"Writer"
            }}
        }"#,
        )
        .unwrap();
        assert_eq!(track.album_artist.as_deref(), Some("Ensemble"));
        assert_eq!(track.track_number, None);
        assert_eq!(track.disc_number, None);
        assert_eq!(track.year, Some(1998));
        assert_eq!(track.replaygain_track_db, None);
        assert_eq!(track.replaygain_album_db, Some(-30.0));
        assert!(!track.has_artwork);
        assert!(!track.has_lyrics);
    }

    #[cfg(unix)]
    #[test]
    fn bounded_output_rejects_overflow_and_times_out_after_stdout_closes() {
        let mut overflow = command("sh");
        overflow.args(["-c", "printf 12345"]);
        assert_eq!(
            bounded_output(overflow, 4, Duration::from_secs(1)).unwrap(),
            None
        );

        let mut stalled = command("sh");
        stalled.args(["-c", "exec 1>&-; while :; do :; done"]);
        assert_eq!(
            bounded_output(stalled, 4, Duration::from_millis(50)).unwrap(),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn oversized_packet_probe_is_aborted_and_keeps_core_track_metadata() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let program = temp.path().join("test-ffprobe");
        let script = format!(
            r#"#!/bin/sh
if [ "$5" = "-select_streams" ]; then
  : > "$0.packet-attempted"
  printf 'pts_time=0.0|duration_time=4.0|size=256\n'
  exec head -c {} /dev/zero
fi
cat <<'JSON'
{{"streams":[{{"codec_type":"audio","codec_name":"flac","duration":"4.0"}}],
  "format":{{"tags":{{"title":"Core title"}}}}}}
JSON
"#,
            PACKET_OUTPUT_LIMIT + 1
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let media = temp.path().join("cached.flac");
        std::fs::write(&media, b"cached audio").unwrap();
        let probe = Probe(SeekableTool {
            program: program.into_os_string().into_string().unwrap().leak(),
            protocol: "fd",
        });
        let start = Instant::now();
        let track = probe.read(&media, "cached.flac".into()).unwrap().unwrap();
        assert!(start.elapsed() < PROBE_TIMEOUT);
        assert!(temp.path().join("test-ffprobe.packet-attempted").is_file());
        assert_eq!(track.title, "Core title");
        assert_eq!(track.codec, "flac");
        assert_eq!(track.duration_secs, Some(4.0));
        assert_eq!(track.bitrate_bps, None);
    }

    #[cfg(unix)]
    #[test]
    fn metadata_probe_falls_back_after_oversized_optional_tags() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let program = temp.path().join("test-ffprobe");
        let script = format!(
            r#"#!/bin/sh
case "$6" in
  '{PROBE_FIELDS}') exec head -c {} /dev/zero ;;
  '{PROBE_CORE_FIELDS}') cat <<'JSON'
{{"streams":[{{"codec_type":"audio","codec_name":"flac","duration":"4.0","bit_rate":"512000"}}],
  "format":{{"tags":{{"title":"Core title","genre":"Ambient"}}}}}}
JSON
  ;;
  *) exit 1 ;;
esac
"#,
            PROBE_OUTPUT_LIMIT + 1
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let media = temp.path().join("cached.flac");
        std::fs::write(&media, b"cached audio").unwrap();
        let probe = Probe(SeekableTool {
            program: program.into_os_string().into_string().unwrap().leak(),
            protocol: "fd",
        });
        let track = probe.read(&media, "cached.flac".into()).unwrap().unwrap();
        assert_eq!(track.title, "Core title");
        assert_eq!(track.genre.as_deref(), Some("Ambient"));
        assert_eq!(track.codec, "flac");
        assert_eq!(track.duration_secs, Some(4.0));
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
