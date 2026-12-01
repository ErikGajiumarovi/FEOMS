use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub artist: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
    pub codec: String,
    pub sample_rate_hz: Option<u32>,
    pub bitrate_bps: Option<u64>,
    pub bitrate_estimated: bool,
    pub bit_depth: Option<u16>,
    pub channels: Option<u16>,
    pub duration_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_number: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc_number: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaygain_track_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaygain_album_db: Option<f64>,
    #[serde(default)]
    pub has_artwork: bool,
    #[serde(default)]
    pub has_lyrics: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size_bytes: Option<u64>,
}

impl Track {
    pub fn is_lossless(&self) -> bool {
        let codec = self.codec.to_ascii_lowercase();
        matches!(
            codec.as_str(),
            "flac"
                | "alac"
                | "wavpack"
                | "ape"
                | "tta"
                | "tak"
                | "shorten"
                | "mlp"
                | "truehd"
                | "wmalossless"
                | "dsd_lsbf"
                | "dsd_msbf"
                | "dsd_lsbf_planar"
                | "dsd_msbf_planar"
        ) || codec.starts_with("pcm_")
            && !matches!(
                codec.as_str(),
                "pcm_alaw" | "pcm_mulaw" | "pcm_vidc" | "pcm_sga"
            )
    }

    pub fn is_hi_res(&self) -> bool {
        self.is_lossless() && (self.sample_rate_hz > Some(48_000) || self.bit_depth >= Some(24))
    }

    pub fn same_audio_stream(&self, other: &Self) -> bool {
        self.id == other.id
            && self.codec == other.codec
            && self.sample_rate_hz == other.sample_rate_hz
            && self.bitrate_bps == other.bitrate_bps
            && self.bit_depth == other.bit_depth
            && self.channels == other.channels
            && self.duration_secs == other.duration_secs
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Library {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive: Option<DriveFolder>,
    pub folder: Option<PathBuf>,
    pub tracks: Vec<Track>,
    pub skipped: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    Stopped,
    Playing,
    Paused,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Playback {
    pub track_id: Option<String>,
    pub phase: Phase,
    pub position_secs: f64,
    pub error: Option<String>,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub repeat_mode: RepeatMode,
    pub shuffle: bool,
    pub ab_loop: Option<AbLoop>,
    pub sleep_timer: Option<SleepTimerState>,
    pub queue_len: usize,
    pub can_next: bool,
    pub can_previous: bool,
    pub context_name: Option<String>,
    pub is_favorite: bool,
    pub last_track_id: Option<String>,
    pub last_position_secs: Option<f64>,
    pub state_revision: u64,
}

impl Default for Playback {
    fn default() -> Self {
        Self {
            track_id: None,
            phase: Phase::default(),
            position_secs: 0.0,
            error: None,
            volume: 1.0,
            muted: false,
            speed: 1.0,
            repeat_mode: RepeatMode::default(),
            shuffle: false,
            ab_loop: None,
            sleep_timer: None,
            queue_len: 0,
            can_next: false,
            can_previous: false,
            context_name: None,
            is_favorite: false,
            last_track_id: None,
            last_position_secs: None,
            state_revision: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveFolder {
    pub downloaded: usize,
    pub reused: usize,
    #[serde(default)]
    pub removed: usize,
    pub id: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayGainMode {
    #[default]
    Off,
    Track,
    Album,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackContextKind {
    Library,
    Album,
    Artist,
    Genre,
    Favorites,
    Playlist,
    SmartPlaylist,
    Custom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueInsertPosition {
    Next,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmartPlaylistKind {
    Favorites,
    MostPlayed,
    RecentlyPlayed,
    Unplayed,
    HiResLossless,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibrarySortBy {
    Title,
    Artist,
    Album,
    Duration,
    Quality,
    RecentlyPlayed,
    MostPlayed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    Asc,
    Desc,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AbLoop {
    pub start_secs: f64,
    pub end_secs: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SleepTimerState {
    pub remaining_secs: Option<u64>,
    pub after_current_track: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaybackContextInfo {
    pub kind: PlaybackContextKind,
    pub id: Option<String>,
    pub name: String,
    pub total_tracks: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueueItem {
    pub item_id: String,
    pub source_key: String,
    pub track_id: String,
    pub track: Option<Track>,
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueueState {
    pub revision: u64,
    pub up_next: Vec<QueueItem>,
    pub context: PlaybackContextInfo,
    pub context_tracks: Vec<String>,
    pub current_index: Option<usize>,
    #[serde(default)]
    pub next_context_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaylistSummary {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub track_count: usize,
    pub total_duration_secs: f64,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaylistItem {
    pub item_id: String,
    pub source_key: String,
    pub track_id: String,
    pub added_at: u64,
    pub track: Option<Track>,
    pub fallback_title: String,
    pub fallback_artist: Option<String>,
    pub fallback_album: Option<String>,
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    pub items: Vec<PlaylistItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: String,
    pub source_key: String,
    pub track_id: String,
    pub position_secs: f64,
    pub label: String,
    pub created_at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlbumSummary {
    pub key: String,
    pub title: String,
    pub artist: Option<String>,
    pub year: Option<u32>,
    pub track_count: usize,
    pub total_duration_secs: f64,
    pub cover_track_id: Option<String>,
    pub lossless: bool,
    pub hi_res: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArtistSummary {
    pub name: String,
    pub track_count: usize,
    pub album_count: usize,
    pub total_duration_secs: f64,
    pub cover_track_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GenreSummary {
    pub name: String,
    pub track_count: usize,
    pub total_duration_secs: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LyricLine {
    pub time_secs: Option<f64>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackLyrics {
    pub track_id: String,
    pub synced: bool,
    pub lines: Vec<LyricLine>,
    pub plain: String,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackArtwork {
    pub track_id: String,
    pub available: bool,
    pub mime_type: Option<String>,
    pub byte_len: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResumeState {
    pub source_key: String,
    pub track_id: String,
    pub position_secs: f64,
    pub updated_at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackPlayStat {
    pub source_key: String,
    pub track_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_track_id: Option<String>,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub play_count: u64,
    pub total_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArtistPlayStat {
    pub artist: String,
    pub play_count: u64,
    pub total_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlbumPlayStat {
    pub album: String,
    pub artist: Option<String>,
    pub play_count: u64,
    pub total_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DailyListeningStat {
    pub date: String,
    pub sessions: u64,
    pub total_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ListeningStats {
    pub period_days: Option<u32>,
    pub total_ms: u64,
    pub total_sessions: u64,
    pub unique_tracks: u64,
    pub streak_days: u32,
    pub top_tracks: Vec<TrackPlayStat>,
    pub top_artists: Vec<ArtistPlayStat>,
    pub top_albums: Vec<AlbumPlayStat>,
    pub daily_activity: Vec<DailyListeningStat>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StorageInfo {
    pub database_bytes: u64,
    pub logical_library_bytes: u64,
    pub cache_disk_bytes: u64,
    pub track_count: usize,
    pub lossless_count: usize,
    pub hi_res_count: usize,
    pub lossy_count: usize,
    pub total_duration_secs: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LibraryPage {
    pub tracks: Vec<Track>,
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub next_offset: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct M3uExport {
    pub filename: String,
    pub content: String,
    pub track_count: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct M3uImportReport {
    pub playlist_id: String,
    pub playlist_name: String,
    pub matched: usize,
    pub unmatched: usize,
}

pub const EQUALIZER_FREQUENCIES: [u32; 10] = [31, 62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqualizerSettings {
    pub enabled: bool,
    pub preset: String,
    pub bands: [f32; 10],
}

impl Default for EqualizerSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: "flat".into(),
            bands: [0.0; 10],
        }
    }
}

impl EqualizerSettings {
    pub fn preset_bands(name: &str) -> Option<[f32; 10]> {
        Some(match name {
            "flat" => [0.; 10],
            "bass_boost" => [6., 5., 4., 2., 0., 0., 0., 0., 0., 0.],
            "vocal" => [-3., -2., -1., 0., 2., 3., 4., 2., 0., -1.],
            "acoustic" => [3., 2., 1., 0., 1., 2., 2., 3., 2., 1.],
            "electronic" => [5., 4., 2., 0., -2., -1., 1., 2., 4., 5.],
            "rock" => [4., 3., 2., 0., -1., -1., 1., 2., 3., 4.],
            "classical" => [3., 2., 1., 0., 0., 0., 0., 1., 2., 3.],
            "late_night" => [-4., -3., -2., 0., 1., 2., 2., 1., -1., -2.],
            _ => return None,
        })
    }

    pub fn sanitized(&self) -> Self {
        Self {
            bands: self.bands.map(|band| {
                if band.is_finite() {
                    band.clamp(-12.0, 12.0)
                } else {
                    0.0
                }
            }),
            ..self.clone()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub repeat_mode: RepeatMode,
    pub shuffle: bool,
    pub replay_gain: ReplayGainMode,
    pub equalizer: EqualizerSettings,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            volume: 1.0,
            muted: false,
            speed: 1.0,
            repeat_mode: RepeatMode::Off,
            shuffle: false,
            replay_gain: ReplayGainMode::Off,
            equalizer: EqualizerSettings::default(),
        }
    }
}

impl AudioSettings {
    pub fn sanitized(&self) -> Self {
        Self {
            volume: sanitized_volume(self.volume),
            speed: sanitized_speed(self.speed),
            equalizer: self.equalizer.sanitized(),
            ..self.clone()
        }
    }
}

pub(crate) fn sanitized_volume(volume: f64) -> f64 {
    if volume.is_nan() {
        1.0
    } else {
        volume.clamp(0.0, 1.0)
    }
}

pub(crate) fn sanitized_speed(speed: f64) -> f64 {
    if speed.is_nan() {
        1.0
    } else {
        speed.clamp(0.5, 2.0)
    }
}

pub(crate) fn sanitized_gain_db(gain_db: f64) -> f64 {
    if gain_db.is_finite() {
        gain_db.clamp(-24.0, 12.0)
    } else {
        0.0
    }
}

pub fn compute_dsp_preamp_db(gain_db: f64, eq: &EqualizerSettings) -> f64 {
    let rg = sanitized_gain_db(gain_db);
    let eq_headroom = if eq.enabled {
        f64::from(
            eq.bands
                .iter()
                .copied()
                .filter(|band| band.is_finite() && *band > 0.0)
                .fold(0.0_f32, f32::max),
        )
    } else {
        0.0
    };
    (rg - eq_headroom).clamp(-36.0, 12.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsp_preserves_six_db_of_replay_gain_at_maximum_eq_boost() {
        let mut eq = EqualizerSettings {
            enabled: true,
            ..EqualizerSettings::default()
        };
        eq.bands[0] = 12.0;
        let first = compute_dsp_preamp_db(-18.0, &eq);
        let second = compute_dsp_preamp_db(-24.0, &eq);
        assert_eq!((first, second, first - second), (-30.0, -36.0, 6.0));
    }
    use serde_json::json;

    #[test]
    fn legacy_track_deserializes_with_compact_optional_metadata() {
        let legacy = json!({
            "id": "disc/song.flac", "title": "Song", "artist": "Artist", "codec": "flac",
            "sample_rate_hz": 96_000, "bitrate_bps": 1_000_000, "bitrate_estimated": true,
            "bit_depth": 24, "channels": 2, "duration_secs": 80.0
        });
        let mut track: Track = serde_json::from_value(legacy).unwrap();
        assert!(track.is_hi_res());
        assert!(!track.has_artwork && !track.has_lyrics);
        let serialized = serde_json::to_value(&track).unwrap();
        for key in [
            "album_artist",
            "genre",
            "year",
            "track_number",
            "disc_number",
            "file_size_bytes",
            "replaygain_track_db",
            "replaygain_album_db",
        ] {
            assert!(serialized.get(key).is_none(), "{key}");
        }
        track.genre = Some("Jazz".into());
        track.has_artwork = true;
        track.replaygain_album_db = Some(-5.25);
        assert_eq!(
            serde_json::from_value::<Track>(serde_json::to_value(&track).unwrap()).unwrap(),
            track
        );
    }

    #[test]
    fn lossless_and_hi_res_use_codec_and_source_thresholds() {
        for codec in [
            "FLAC",
            "alac",
            "pcm_s24le",
            "wavpack",
            "ape",
            "tta",
            "truehd",
        ] {
            let mut track = Track {
                codec: codec.into(),
                sample_rate_hz: Some(48_000),
                bit_depth: Some(16),
                ..Track::default()
            };
            assert!(track.is_lossless(), "{codec}");
            assert!(!track.is_hi_res());
            track.bit_depth = Some(24);
            assert!(track.is_hi_res());
            track.bit_depth = None;
            track.sample_rate_hz = Some(48_001);
            assert!(track.is_hi_res());
        }
        for codec in [
            "",
            "mp3",
            "aac",
            "opus",
            "pcm_alaw",
            "pcm_mulaw",
            "pcm_vidc",
            "pcm_sga",
        ] {
            let track = Track {
                codec: codec.into(),
                sample_rate_hz: Some(192_000),
                bit_depth: Some(32),
                ..Track::default()
            };
            assert!(!track.is_lossless() && !track.is_hi_res(), "{codec}");
        }
    }

    #[test]
    fn stream_comparison_ignores_enrichment_and_checks_each_stream_property() {
        let original = Track::default();
        let enriched = Track {
            title: "Updated title".into(),
            album: Some("Album".into()),
            genre: Some("Jazz".into()),
            year: Some(2022),
            has_artwork: true,
            bitrate_estimated: true,
            file_size_bytes: Some(42),
            ..original.clone()
        };
        assert!(original.same_audio_stream(&enriched));
        for different in [
            Track {
                id: "another".into(),
                ..original.clone()
            },
            Track {
                codec: "mp3".into(),
                ..original.clone()
            },
            Track {
                sample_rate_hz: Some(48_000),
                ..original.clone()
            },
            Track {
                bitrate_bps: Some(44),
                ..original.clone()
            },
            Track {
                bit_depth: Some(24),
                ..original.clone()
            },
            Track {
                channels: Some(2),
                ..original.clone()
            },
            Track {
                duration_secs: Some(40.0),
                ..original.clone()
            },
        ] {
            assert!(!original.same_audio_stream(&different), "{different:?}");
        }
    }

    #[test]
    fn settings_defaults_presets_and_sanitization() {
        let defaults = AudioSettings::default();
        assert_eq!(
            serde_json::from_value::<AudioSettings>(json!({})).unwrap(),
            defaults
        );
        assert_eq!(defaults.volume, 1.0);
        assert_eq!(defaults.speed, 1.0);
        assert_eq!(defaults.repeat_mode, RepeatMode::Off);
        assert_eq!(defaults.replay_gain, ReplayGainMode::Off);
        assert!(!defaults.equalizer.enabled);
        assert_eq!(defaults.equalizer.preset, "flat");
        assert_eq!(defaults.equalizer.bands, [0.0; 10]);
        for preset in [
            "flat",
            "bass_boost",
            "vocal",
            "acoustic",
            "electronic",
            "rock",
            "classical",
            "late_night",
        ] {
            let bands = EqualizerSettings::preset_bands(preset).unwrap();
            assert!(bands.iter().all(|band| (-12.0..=12.0).contains(band)));
            assert_eq!(bands == [0.0; 10], preset == "flat");
        }
        assert!(EqualizerSettings::preset_bands("unknown").is_none());
        let settings = AudioSettings {
            volume: -0.8,
            speed: 5.0,
            muted: true,
            replay_gain: ReplayGainMode::Album,
            equalizer: EqualizerSettings {
                enabled: true,
                preset: "custom".into(),
                bands: [
                    f32::NAN,
                    f32::INFINITY,
                    -f32::INFINITY,
                    -13.,
                    13.,
                    1.,
                    -1.,
                    0.,
                    0.,
                    0.,
                ],
            },
            ..defaults
        }
        .sanitized();
        assert_eq!((settings.volume, settings.speed), (0.0, 2.0));
        assert!(settings.muted && settings.equalizer.enabled);
        assert_eq!(settings.equalizer.preset, "custom");
        assert_eq!(
            settings.equalizer.bands,
            [0., 0., 0., -12., 12., 1., -1., 0., 0., 0.]
        );
        assert_eq!(sanitized_volume(f64::NAN), 1.0);
        assert_eq!(sanitized_speed(f64::NAN), 1.0);
        assert_eq!(sanitized_speed(-1.0), 0.5);
        assert_eq!(sanitized_volume(4.0), 1.0);
    }

    #[test]
    fn playback_legacy_state_and_wire_enums_keep_expected_defaults() {
        let playback: Playback = serde_json::from_value(json!({
            "track_id": "id", "phase": "paused", "position_secs": 1.5, "error": null,
        }))
        .unwrap();
        assert_eq!(
            playback,
            Playback {
                track_id: Some("id".into()),
                phase: Phase::Paused,
                position_secs: 1.5,
                ..Playback::default()
            }
        );
        assert_eq!(playback.volume, 1.0);
        assert_eq!(playback.speed, 1.0);
        assert_eq!(json!(RepeatMode::One), "one");
        assert_eq!(json!(ReplayGainMode::Track), "track");
        assert_eq!(json!(SmartPlaylistKind::HiResLossless), "hi_res_lossless");
        assert_eq!(json!(PlaybackContextKind::SmartPlaylist), "smart_playlist");
        assert_eq!(json!(QueueInsertPosition::Next), "next");
        assert_eq!(json!(LibrarySortBy::RecentlyPlayed), "recently_played");
        assert_eq!(json!(SortDirection::Desc), "desc");
    }
}
