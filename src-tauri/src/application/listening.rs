use crate::domain::Track;
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ListenEntry {
    pub session_id: String,
    pub source_key: String,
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
}
