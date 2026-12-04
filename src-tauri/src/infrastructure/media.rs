use super::{collection, local_files, probe};
use crate::application::ports::MediaInspector;
use crate::domain::{Library, LyricLine, StorageInfo, TrackLyrics};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub(super) const MAX_LYRICS_BYTES: usize = 512 * 1024;
#[cfg(desktop)]
const MAX_ARTWORK_BYTES: usize = 256 * 1024;

pub struct PlatformMediaInspector {
    profile_dir: PathBuf,
    database_path: PathBuf,
}

impl PlatformMediaInspector {
    pub fn new(profile_dir: PathBuf, database_path: PathBuf) -> Self {
        Self {
            profile_dir,
            database_path,
        }
    }
}

impl MediaInspector for PlatformMediaInspector {
    fn extract_artwork(&self, path: &Path) -> Result<Option<(String, Vec<u8>)>, String> {
        let path = local_media_path(path).map_err(|e| e.to_string())?;
        extract_embedded_artwork(&path)
    }

    fn extract_lyrics(
        &self,
        path: &Path,
        library_root: &Path,
    ) -> Result<Option<TrackLyrics>, String> {
        let root = local_files::canonical_local(library_root).map_err(|e| e.to_string())?;
        let path = local_media_path(path).map_err(|e| e.to_string())?;
        if !path.starts_with(&root) || !root.is_dir() {
            return Err("Файл больше не находится в выбранной папке.".into());
        }

        #[cfg(desktop)]
        let embedded = probe::read_embedded_lyrics(&path)?;
        #[cfg(mobile)]
        let embedded = probe::extract_embedded_lyrics(&path)?;
        Ok(embedded.and_then(|text| parse_lyrics(&text, "embedded")))
    }

    fn storage_info(&self, library: &Library) -> Result<StorageInfo, String> {
        let database_bytes = ["", "-wal", "-shm"].into_iter().fold(0u64, |sum, suffix| {
            let mut path = self.database_path.as_os_str().to_owned();
            path.push(suffix);
            sum.saturating_add(file_size(Path::new(&path)).unwrap_or_default())
        });
        let root = library
            .folder
            .as_deref()
            .and_then(|path| local_files::canonical_local(path).ok());
        let cache_root = local_files::canonical_local(&self.profile_dir.join("drive")).ok();
        let mut info = StorageInfo {
            database_bytes,
            cache_disk_bytes: tree_bytes(cache_root.into_iter().collect()),
            track_count: library.tracks.len(),
            ..StorageInfo::default()
        };
        for track in &library.tracks {
            info.lossless_count += usize::from(track.is_lossless());
            info.hi_res_count += usize::from(track.is_hi_res());
            info.total_duration_secs += track.duration_secs.unwrap_or_default();
            let size = track.file_size_bytes.or_else(|| {
                let path = collection::resolve(root.as_deref()?, &track.id).ok()?;
                file_size(&path)
            });
            info.logical_library_bytes = info
                .logical_library_bytes
                .saturating_add(size.unwrap_or_default());
        }
        info.lossy_count = info.track_count - info.lossless_count;
        Ok(info)
    }
}

pub(super) fn local_media_path(path: &Path) -> io::Result<PathBuf> {
    let path = local_files::canonical_local(path)?;
    if !path.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Требуется обычный файл.",
        ));
    }
    Ok(path)
}

#[cfg(all(desktop, target_os = "macos"))]
const FFMPEG_PATHS: &[&str] = &[
    "ffmpeg",
    "/opt/homebrew/bin/ffmpeg",
    "/usr/local/bin/ffmpeg",
    "/opt/local/bin/ffmpeg",
];
#[cfg(all(desktop, target_os = "linux"))]
const FFMPEG_PATHS: &[&str] = &["ffmpeg", "/usr/bin/ffmpeg", "/usr/local/bin/ffmpeg"];
#[cfg(all(desktop, not(any(target_os = "macos", target_os = "linux"))))]
const FFMPEG_PATHS: &[&str] = &["ffmpeg"];

#[cfg(desktop)]
fn extract_embedded_artwork(path: &Path) -> Result<Option<(String, Vec<u8>)>, String> {
    let Ok(ffmpeg) = probe::SeekableTool::discover("ffmpeg", FFMPEG_PATHS) else {
        return Ok(None);
    };
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut cmd = ffmpeg.input(file, &["-nostdin"]);
    cmd.args([
        "-map",
        "0:v:0",
        "-frames:v",
        "1",
        "-vf",
        "scale='min(512,iw)':'min(512,ih)':force_original_aspect_ratio=decrease",
        "-c:v",
        "mjpeg",
        "-q:v",
        "4",
        "-f",
        "image2pipe",
        "pipe:1",
    ]);
    let output = probe::bounded_output(cmd, MAX_ARTWORK_BYTES, std::time::Duration::from_secs(8));
    match output {
        Ok(bytes) => Ok(bytes
            .filter(|bytes| bytes.starts_with(&[0xff, 0xd8]))
            .map(|bytes| ("image/jpeg".into(), bytes))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Не удалось извлечь обложку: {e}")),
    }
}

#[cfg(mobile)]
use probe::extract_embedded_artwork;

pub(super) fn is_lyrics_tag(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    matches!(key.as_str(), "lyrics" | "unsyncedlyrics" | "uslt")
        || key.starts_with("lyrics-")
        || key.starts_with("lyrics:")
}

fn leading_digits(text: &str) -> &str {
    let text = text.trim_start();
    let count = text.bytes().take_while(u8::is_ascii_digit).count();
    &text[..count]
}

pub(super) fn parse_number(text: &str) -> Option<u32> {
    leading_digits(text)
        .parse()
        .ok()
        .filter(|number| *number > 0)
}

pub(super) fn parse_year(text: &str) -> Option<u32> {
    let digits = leading_digits(text);
    if digits.len() != 4 {
        return None;
    }
    digits
        .parse()
        .ok()
        .filter(|year| (1000..=2999).contains(year))
}

pub(super) fn parse_gain(text: &str) -> Option<f64> {
    let text = text.trim();
    let value = text
        .get(text.len().saturating_sub(2)..)
        .filter(|suffix| suffix.eq_ignore_ascii_case("db"))
        .map_or(text, |_| text[..text.len() - 2].trim_end());
    let db: f64 = value.parse().ok()?;
    db.is_finite().then(|| db.clamp(-30.0, 30.0))
}

fn parse_lyrics(text: &str, source: &str) -> Option<TrackLyrics> {
    const MAX_EXPANDED_BYTES: usize = 4 * MAX_LYRICS_BYTES;
    let mut offset_ms = 0i64;
    let mut lines = Vec::new();
    let mut plain = Vec::new();
    let mut expanded_bytes = 0usize;

    for raw in text.trim_start_matches('\u{feff}').lines() {
        let mut rest = raw.trim();
        let mut timestamps = Vec::new();
        while let Some((tag, following)) = rest.strip_prefix('[').and_then(|s| s.split_once(']')) {
            if let Some(time) = parse_timestamp(tag) {
                timestamps.push(time);
            } else if let Some((key, value)) = tag.split_once(':').filter(|(key, _)| {
                !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_alphabetic())
            }) {
                if key.eq_ignore_ascii_case("offset") {
                    offset_ms = value.trim().parse().unwrap_or(offset_ms);
                }
            } else {
                break;
            }
            rest = following.trim_start();
        }
        if rest.is_empty() {
            continue;
        }

        expanded_bytes =
            expanded_bytes.saturating_add(rest.len().saturating_mul(timestamps.len().max(1)));
        if expanded_bytes > MAX_EXPANDED_BYTES {
            return None;
        }
        plain.push(rest);
        if timestamps.is_empty() {
            lines.push(LyricLine {
                time_secs: None,
                text: rest.into(),
            });
        } else {
            lines.extend(timestamps.into_iter().map(|time| LyricLine {
                time_secs: Some(time),
                text: rest.into(),
            }));
        }
    }

    if lines.is_empty() {
        return None;
    }
    let mut synced = false;
    for line in &mut lines {
        if let Some(time) = &mut line.time_secs {
            // A positive LRC offset makes the line appear earlier.
            *time = (*time - offset_ms as f64 / 1000.0).max(0.0);
            synced = true;
        }
    }
    lines.sort_by(|a, b| {
        a.time_secs
            .unwrap_or(f64::INFINITY)
            .total_cmp(&b.time_secs.unwrap_or(f64::INFINITY))
    });
    Some(TrackLyrics {
        track_id: String::new(),
        synced,
        lines,
        plain: plain.join("\n"),
        source: source.into(),
    })
}

fn parse_timestamp(tag: &str) -> Option<f64> {
    fn decimal(part: &str) -> Option<u32> {
        part.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| part.parse().ok())
            .flatten()
    }

    let (minutes, time) = tag.split_once(':')?;
    let (seconds, millis) = match time.split_once('.') {
        Some((seconds, fraction)) if (1..=3).contains(&fraction.len()) => (
            seconds,
            decimal(fraction)? * 10u32.pow((3 - fraction.len()) as u32),
        ),
        Some(_) => return None,
        None => (time, 0),
    };
    let seconds = decimal(seconds).filter(|seconds| *seconds < 60)?;
    Some(f64::from(decimal(minutes)?) * 60.0 + f64::from(seconds) + f64::from(millis) / 1000.0)
}

fn file_size(path: &Path) -> Option<u64> {
    let metadata = fs::metadata(path).ok()?;
    metadata.is_file().then_some(metadata.len())
}

fn tree_bytes(mut pending: Vec<PathBuf>) -> u64 {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    let mut seen = std::collections::HashSet::new();
    let mut total = 0u64;
    while let Some(path) = pending.pop() {
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.is_dir() && local_files::available(&path).unwrap_or(false) {
            if let Ok(entries) = fs::read_dir(path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            }
        } else if metadata.is_file() {
            #[cfg(unix)]
            if !seen.insert((metadata.dev(), metadata.ino())) {
                continue;
            }
            total = total.saturating_add(metadata.len());
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sorted_lrc_with_multiple_timestamps_and_offset() {
        let lyrics = parse_lyrics(
            "\u{feff}[ar:Artist]\r\n[ti:Title]\n[01:02.50][00:12.00] Chorus\n\n\
             [00:01] Intro\n[00:03.125] Verse\n[offset:+500]\n",
            "sidecar_lrc",
        )
        .unwrap();
        assert!(lyrics.synced);
        assert!(lyrics.track_id.is_empty());
        assert_eq!(lyrics.source, "sidecar_lrc");
        assert_eq!(lyrics.plain, "Chorus\nIntro\nVerse");
        let lines: Vec<_> = lyrics
            .lines
            .iter()
            .map(|line| (line.time_secs, line.text.as_str()))
            .collect();
        assert_eq!(
            lines,
            [
                (Some(0.5), "Intro"),
                (Some(2.625), "Verse"),
                (Some(11.5), "Chorus"),
                (Some(62.0), "Chorus"),
            ]
        );
        let lyrics = parse_lyrics("[offset:-750]\n[00:00.25]Lead\nUntimed", "embedded").unwrap();
        assert_eq!(lyrics.lines[0].time_secs, Some(1.0));
        assert_eq!(lyrics.lines[1].time_secs, None);
        let clamped = parse_lyrics("[offset:500]\n[00:00.25]Lead", "embedded").unwrap();
        assert_eq!(clamped.lines[0].time_secs, Some(0.0));
    }

    #[test]
    fn preserves_plain_text_and_ignores_empty_lyrics() {
        let lyrics = parse_lyrics("\n [Chorus]\n First \n  \n Second\n", "sidecar_txt").unwrap();
        assert!(!lyrics.synced);
        assert!(lyrics.lines.iter().all(|line| line.time_secs.is_none()));
        assert_eq!(lyrics.plain, "[Chorus]\nFirst\nSecond");
        assert!(parse_lyrics("\u{feff}\n [ar:Artist]\n[00:01] \n", "embedded").is_none());
        assert!(parse_timestamp("00:60").is_none());
        assert!(parse_timestamp("00:12.x").is_none());
    }

    #[cfg(desktop)]
    #[test]
    fn extracts_jpeg_and_lyrics_from_real_flac() {
        let (Ok(ffmpeg), Ok(probe)) = (
            probe::SeekableTool::discover("ffmpeg", FFMPEG_PATHS),
            probe::Probe::discover(),
        ) else {
            eprintln!("FFmpeg and ffprobe with seekable stdin are needed for this test");
            return;
        };

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("media.flac");
        let output = ffmpeg
            .command()
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=sample_rate=96000",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=640x320",
                "-map",
                "0:a",
                "-map",
                "1:v",
                "-c:a",
                "flac",
                "-c:v",
                "png",
                "-frames:v",
                "1",
                "-disposition:v",
                "attached_pic",
                "-metadata",
                "lyrics-eng=[00:00.250]Embedded lyric",
                "-t",
                "0.2",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );

        let inspector = PlatformMediaInspector::new(temp.path().into(), temp.path().join("db"));
        let (mime, art) = inspector.extract_artwork(&path).unwrap().unwrap();
        assert_eq!(mime, "image/jpeg");
        assert!(art.starts_with(&[0xff, 0xd8]));
        assert!(art.ends_with(&[0xff, 0xd9]));
        assert!(art.len() <= MAX_ARTWORK_BYTES);

        let track = probe.read(&path, "media.flac".into()).unwrap().unwrap();
        assert!(track.has_artwork && track.has_lyrics);
        assert_eq!(track.sample_rate_hz, Some(96_000));
        assert_eq!(
            track.file_size_bytes,
            Some(fs::metadata(&path).unwrap().len())
        );
        let lyrics = inspector
            .extract_lyrics(&path, temp.path())
            .unwrap()
            .unwrap();
        assert_eq!(lyrics.source, "embedded");
        assert_eq!(lyrics.plain, "Embedded lyric");
        assert_eq!(lyrics.lines[0].time_secs, Some(0.25));
    }

    #[cfg(unix)]
    #[test]
    fn counts_hard_links_once_on_disk_and_each_active_track_logically() {
        use crate::domain::Track;

        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("profile");
        let old = profile.join("drive/old");
        let new = profile.join("drive/new");
        for dir in [&old, &new] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(old.join("track"), [0; 100]).unwrap();
        for path in [
            new.join("track"),
            new.join("hi-res.flac"),
            new.join("copy.flac"),
        ] {
            fs::hard_link(old.join("track"), path).unwrap();
        }
        fs::write(new.join("lossy.mp3"), [0; 25]).unwrap();
        fs::write(profile.join("db.sqlite"), [0; 40]).unwrap();
        fs::write(profile.join("db.sqlite-wal"), [0; 10]).unwrap();
        fs::write(profile.join("db.sqlite-shm"), [0; 5]).unwrap();
        let inspector = PlatformMediaInspector::new(profile.clone(), profile.join("db.sqlite"));
        let info = inspector
            .storage_info(&Library {
                folder: Some(new),
                tracks: vec![
                    Track {
                        id: "hi-res.flac".into(),
                        codec: "flac".into(),
                        sample_rate_hz: Some(96_000),
                        duration_secs: Some(20.0),
                        file_size_bytes: Some(100),
                        ..Track::default()
                    },
                    Track {
                        id: "copy.flac".into(),
                        codec: "flac".into(),
                        duration_secs: Some(20.0),
                        ..Track::default()
                    },
                    Track {
                        id: "lossy.mp3".into(),
                        codec: "mp3".into(),
                        duration_secs: Some(3.0),
                        ..Track::default()
                    },
                ],
                ..Library::default()
            })
            .unwrap();
        assert_eq!(
            info,
            StorageInfo {
                database_bytes: 55,
                logical_library_bytes: 225,
                cache_disk_bytes: 125,
                track_count: 3,
                lossless_count: 2,
                hi_res_count: 1,
                lossy_count: 1,
                total_duration_secs: 43.0,
            }
        );
    }
}
