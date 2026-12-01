use crate::domain::{ListeningStats, Track};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListenEntry {
    pub session_id: String,
    pub source_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_track_id: Option<String>,
    pub track: Track,
    pub started_at: u64,
    pub listened_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ListeningHistory {
    pub total_ms: u64,
    pub total_sessions: u64,
    pub entries: Vec<ListenEntry>,
}

/// Source key to (play count, listened milliseconds, latest start timestamp).
pub type TrackPlayCounts = HashMap<String, (u64, u64, u64)>;

pub trait ListeningStore: Send + Sync {
    /// Record the total elapsed listening for a session, in milliseconds.
    /// Repeating an earlier checkpoint leaves the session's progress intact.
    fn checkpoint(
        &self,
        session_id: &str,
        source_key: &str,
        track: &Track,
        started_at: u64,
        listened_ms: u64,
    ) -> Result<(), String>;

    fn history(&self, offset: u32, limit: u32) -> Result<ListeningHistory, String>;

    fn history_filtered(
        &self,
        offset: u32,
        limit: u32,
        _query: Option<&str>,
    ) -> Result<ListeningHistory, String> {
        self.history(offset, limit)
    }

    fn export_history(&self, query: Option<&str>) -> Result<ListeningHistory, String> {
        let mut history = self.history_filtered(0, u32::MAX, query)?;
        history.total_ms = history.entries.iter().map(|entry| entry.listened_ms).sum();
        history.total_sessions = history.entries.len() as u64;
        Ok(history)
    }

    fn stats(&self, days: Option<u32>, _limit: u32) -> Result<ListeningStats, String> {
        Ok(ListeningStats {
            period_days: days,
            ..ListeningStats::default()
        })
    }

    fn track_play_counts(&self) -> Result<TrackPlayCounts, String> {
        Ok(HashMap::new())
    }

    fn delete_session(&self, _session_id: &str) -> Result<bool, String> {
        Ok(false)
    }

    fn clear_history(&self) -> Result<u64, String> {
        Ok(0)
    }
}
