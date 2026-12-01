use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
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
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Library {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive: Option<DriveFolder>,
    pub folder: Option<PathBuf>,
    pub tracks: Vec<Track>,
    pub skipped: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    Stopped,
    Playing,
    Paused,
    Error,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Playback {
    pub track_id: Option<String>,
    pub phase: Phase,
    pub position_secs: f64,
    pub error: Option<String>,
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
