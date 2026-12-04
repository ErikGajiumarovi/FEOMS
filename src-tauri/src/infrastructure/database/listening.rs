use super::{database_error, query_rows, DeviceDatabase};
use crate::search::search_text;
use crate::{
    application::listening::{ListenEntry, ListeningHistory, ListeningStore, TrackPlayCounts},
    domain::{
        AlbumPlayStat, ArtistPlayStat, DailyListeningStat, ListeningStats, Track,
        TrackListeningMetrics, TrackPlayStat,
    },
};
use rusqlite::{params, Connection, Row};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn write_checkpoint(
    connection: &Connection,
    session_id: &str,
    source_key: &str,
    track: &Track,
    started_at: u64,
    listened_ms: u64,
) -> Result<(), String> {
    if listened_ms == 0 {
        return Ok(());
    }
    let metadata = serde_json::to_string(track).map_err(database_error)?;
    let changed = connection
        .execute(
            "INSERT INTO listening_sessions
                    (session_id, source_key, track_id, track_metadata, started_at, listened_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (session_id) DO UPDATE SET
                    listened_ms = MAX(listening_sessions.listened_ms, excluded.listened_ms)
                 WHERE listening_sessions.source_key = excluded.source_key
                    AND listening_sessions.track_id = excluded.track_id
                    AND listening_sessions.started_at = excluded.started_at",
            params![
                session_id,
                source_key,
                track.id,
                metadata,
                started_at,
                listened_ms
            ],
        )
        .map_err(database_error)?;
    if changed == 0 {
        return Err(
            "Сеанс прослушивания уже связан с другим треком, источником или временем начала."
                .into(),
        );
    }
    Ok(())
}

impl ListeningStore for DeviceDatabase {
    fn checkpoint(
        &self,
        session_id: &str,
        source_key: &str,
        track: &Track,
        started_at: u64,
        listened_ms: u64,
    ) -> Result<(), String> {
        let profile = self.profile_for_track(source_key)?;
        let mut connection = profile.lock()?;
        if profile.identity().is_none() {
            return write_checkpoint(
                &connection,
                session_id,
                source_key,
                track,
                started_at,
                listened_ms,
            );
        }
        let tx = connection.transaction().map_err(database_error)?;
        let tombstone: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sync_deleted
            WHERE kind='listen' AND id=?1)",
                [session_id],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        if !tombstone && listened_ms > 0 {
            let mut track = track.clone();
            track.id = track.id.replace('\\', "/");
            write_checkpoint(&tx, session_id, source_key, &track, started_at, listened_ms)?;
            let (actual_metadata, actual_ms): (String, u64) = tx
                .query_row(
                    "SELECT track_metadata,listened_ms FROM listening_sessions WHERE session_id=?1",
                    [session_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(database_error)?;
            profile.save_draft(
                &tx,
                session_id,
                &crate::application::user_sync::Change::Listen {
                    id: session_id.into(),
                    source: source_key.into(),
                    track: Box::new(
                        serde_json::from_str(&actual_metadata).map_err(database_error)?,
                    ),
                    started_at,
                    milliseconds: actual_ms,
                },
            )?;
        }
        tx.commit().map_err(database_error)
    }

    fn history(&self, offset: u32, limit: u32) -> Result<ListeningHistory, String> {
        let profile = self.personal_profile()?;
        let mut connection = profile.lock()?;
        let transaction = connection.transaction().map_err(database_error)?;
        let (total_ms, total_sessions) = transaction
            .query_row(
                "SELECT COALESCE(SUM(listened_ms), 0), COUNT(*) FROM listening_sessions",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(database_error)?;
        let tie_break = if profile.identity().is_some() {
            "session_id"
        } else {
            "sequence"
        };
        let mut statement = transaction
            .prepare(&format!(
                "SELECT session_id, source_key, track_metadata, started_at, listened_ms
                 FROM listening_sessions ORDER BY started_at DESC, {tie_break} DESC LIMIT ?1 OFFSET ?2",
            ))
            .map_err(database_error)?;
        let mut rows = statement
            .query(params![limit, offset])
            .map_err(database_error)?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next().map_err(database_error)? {
            entries.push(listen_entry(row)?);
        }
        Ok(ListeningHistory {
            total_ms,
            total_sessions,
            entries,
        })
    }

    fn history_filtered(
        &self,
        offset: u32,
        limit: u32,
        query: Option<&str>,
    ) -> Result<ListeningHistory, String> {
        let query = search_text(query.unwrap_or_default());
        let terms: Vec<_> = query.split_whitespace().collect();
        if terms.is_empty() {
            return self.history(offset, limit);
        }
        let profile = self.personal_profile()?;
        let connection = profile.lock()?;
        filtered_history(
            &connection,
            &terms,
            offset,
            limit as usize,
            profile.identity().is_some(),
        )
    }

    fn stats(
        &self,
        days: Option<u32>,
        limit: u32,
        include_track_metrics: bool,
    ) -> Result<ListeningStats, String> {
        let today = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(database_error)?
            .as_secs()
            / SECONDS_PER_DAY;
        self.personal_profile()?
            .stats_at(days, limit, today, include_track_metrics)
    }

    fn track_play_counts(&self) -> Result<TrackPlayCounts, String> {
        let profile = self.personal_profile()?;
        let connection = profile.lock()?;
        track_play_counts(&connection, 0, i64::MAX as u64)
    }

    fn delete_session(&self, session_id: &str) -> Result<bool, String> {
        let profile = self.personal_profile()?;
        if profile.identity().is_some() {
            return profile.delete_shared_listen(session_id);
        }
        let db = profile.lock()?;
        db.execute(
            "DELETE FROM listening_sessions WHERE session_id = ?1",
            [session_id],
        )
        .map(|count| count > 0)
        .map_err(database_error)
    }

    fn session_deleted(&self, session_id: &str) -> Result<bool, String> {
        self.has_deleted_listen(session_id)
    }
}

fn track_play_counts(
    connection: &Connection,
    start: u64,
    end: u64,
) -> Result<TrackPlayCounts, String> {
    let counts = query_rows(
        connection,
        "SELECT source_key, COUNT(*), SUM(listened_ms), MAX(started_at)
         FROM listening_sessions WHERE started_at BETWEEN ?1 AND ?2 GROUP BY source_key",
        params![start, end],
        |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?))),
    )?;
    Ok(counts.into_iter().collect())
}

fn filtered_history(
    connection: &rusqlite::Connection,
    terms: &[&str],
    offset: u32,
    limit: usize,
    shared: bool,
) -> Result<ListeningHistory, String> {
    let tie_break = if shared { "session_id" } else { "sequence" };
    let mut statement = connection
        .prepare(&format!(
            "SELECT session_id, source_key, track_metadata, started_at, listened_ms
             FROM listening_sessions ORDER BY started_at DESC, {tie_break} DESC",
        ))
        .map_err(database_error)?;
    let mut rows = statement.query([]).map_err(database_error)?;
    let mut result = ListeningHistory::default();
    while let Some(row) = rows.next().map_err(database_error)? {
        let entry = listen_entry(row)?;
        if !terms.is_empty() {
            let track = &entry.track;
            let text = search_text(&format!(
                "{} {} {}",
                track.title,
                track.artist.as_deref().unwrap_or_default(),
                track.album.as_deref().unwrap_or_default()
            ));
            if !terms.iter().all(|term| text.contains(term)) {
                continue;
            }
        }
        result.total_ms += entry.listened_ms;
        if result.total_sessions >= u64::from(offset) && result.entries.len() < limit {
            result.entries.push(entry);
        }
        result.total_sessions += 1;
    }
    Ok(result)
}

pub(super) fn listen_entry(row: &Row<'_>) -> Result<ListenEntry, String> {
    let metadata: String = row.get(2).map_err(database_error)?;
    Ok(ListenEntry {
        session_id: row.get(0).map_err(database_error)?,
        source_key: row.get(1).map_err(database_error)?,
        available_track_id: None,
        track: serde_json::from_str(&metadata).map_err(database_error)?,
        started_at: row.get(3).map_err(database_error)?,
        listened_ms: row.get(4).map_err(database_error)?,
    })
}

const SECONDS_PER_DAY: u64 = 86_400;

impl DeviceDatabase {
    pub(super) fn stats_at(
        &self,
        days: Option<u32>,
        limit: u32,
        today: u64,
        include_track_metrics: bool,
    ) -> Result<ListeningStats, String> {
        let mut connection = self.lock()?;
        let tx = connection.transaction().map_err(database_error)?;
        // Periods are UTC calendar days, and include the current day.
        let tomorrow = (today + 1) * SECONDS_PER_DAY;
        let end = days.map_or(i64::MAX as u64, |_| tomorrow - 1);
        let start = days.map_or(0, |days| {
            (today + 1).saturating_sub(u64::from(days)) * SECONDS_PER_DAY
        });
        let (total_ms, total_sessions, unique_tracks) = tx
            .query_row(
                "SELECT COALESCE(SUM(listened_ms), 0), COUNT(*), COUNT(DISTINCT source_key)
             FROM listening_sessions WHERE started_at BETWEEN ?1 AND ?2",
                params![start, end],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(database_error)?;
        let top_tracks = query_rows(
            &tx,
            &format!(
                "WITH stats AS (
                SELECT source_key, track_id, track_metadata,
                    COUNT(*) OVER (PARTITION BY source_key) AS play_count,
                    SUM(listened_ms) OVER (PARTITION BY source_key) AS total_ms,
                    ROW_NUMBER() OVER (
                        PARTITION BY source_key ORDER BY started_at DESC, {} DESC
                    ) AS latest
                FROM listening_sessions WHERE started_at BETWEEN ?1 AND ?2
             )
             SELECT source_key, track_id, json_extract(track_metadata, '$.title'),
                json_extract(track_metadata, '$.artist'), json_extract(track_metadata, '$.album'),
                play_count, total_ms FROM stats WHERE latest = 1
             ORDER BY play_count DESC, total_ms DESC, source_key LIMIT ?3",
                if self.identity().is_some() {
                    "session_id"
                } else {
                    "sequence"
                }
            ),
            params![start, end, limit],
            |row| {
                Ok(TrackPlayStat {
                    source_key: row.get(0)?,
                    track_id: row.get(1)?,
                    available_track_id: None,
                    title: row.get(2)?,
                    artist: row.get(3)?,
                    album: row.get(4)?,
                    play_count: row.get(5)?,
                    total_ms: row.get(6)?,
                })
            },
        )?;
        let top_artists = query_rows(
            &tx,
            "SELECT json_extract(track_metadata, '$.artist') AS artist, COUNT(*), SUM(listened_ms)
             FROM listening_sessions
             WHERE started_at BETWEEN ?1 AND ?2 AND artist <> ''
             GROUP BY artist ORDER BY COUNT(*) DESC, SUM(listened_ms) DESC, artist LIMIT ?3",
            params![start, end, limit],
            |row| {
                Ok(ArtistPlayStat {
                    artist: row.get(0)?,
                    play_count: row.get(1)?,
                    total_ms: row.get(2)?,
                })
            },
        )?;
        let top_albums = query_rows(
            &tx,
            "SELECT json_extract(track_metadata, '$.album') AS album,
                COALESCE(json_extract(track_metadata, '$.album_artist'),
                    json_extract(track_metadata, '$.artist')) AS artist,
                COUNT(*), SUM(listened_ms)
             FROM listening_sessions
             WHERE started_at BETWEEN ?1 AND ?2 AND album <> ''
             GROUP BY album, artist ORDER BY COUNT(*) DESC, SUM(listened_ms) DESC, album, artist
             LIMIT ?3",
            params![start, end, limit],
            |row| {
                Ok(AlbumPlayStat {
                    album: row.get(0)?,
                    artist: row.get(1)?,
                    play_count: row.get(2)?,
                    total_ms: row.get(3)?,
                })
            },
        )?;
        let daily_activity = query_rows(
            &tx,
            "SELECT date(started_at, 'unixepoch') AS day, COUNT(*), SUM(listened_ms)
             FROM listening_sessions WHERE started_at BETWEEN ?1 AND ?2
             GROUP BY day HAVING day IS NOT NULL ORDER BY day",
            params![start, end],
            |row| {
                Ok(DailyListeningStat {
                    date: row.get(0)?,
                    sessions: row.get(1)?,
                    total_ms: row.get(2)?,
                })
            },
        )?;
        let mut statement = tx
            .prepare(
                "SELECT DISTINCT started_at / ?1 AS day FROM listening_sessions
             WHERE started_at < ?2 ORDER BY day DESC",
            )
            .map_err(database_error)?;
        let mut rows = statement
            .query(params![SECONDS_PER_DAY, tomorrow])
            .map_err(database_error)?;
        let mut streak_days = 0;
        let mut expected = today;
        while let Some(row) = rows.next().map_err(database_error)? {
            let day: u64 = row.get(0).map_err(database_error)?;
            if streak_days == 0 && today.checked_sub(1) == Some(day) {
                expected = day;
            }
            if day != expected {
                break;
            }
            streak_days += 1;
            let Some(previous) = day.checked_sub(1) else {
                break;
            };
            expected = previous;
        }
        let track_metrics = if include_track_metrics {
            Some(
                track_play_counts(&tx, start, end)?
                    .into_iter()
                    .map(|(key, (play_count, total_ms, last_played_at))| {
                        (
                            key,
                            TrackListeningMetrics {
                                play_count,
                                total_ms,
                                last_played_at,
                            },
                        )
                    })
                    .collect(),
            )
        } else {
            None
        };
        Ok(ListeningStats {
            period_days: days,
            total_ms,
            total_sessions,
            unique_tracks,
            streak_days,
            top_tracks,
            top_artists,
            top_albums,
            daily_activity,
            track_metrics,
        })
    }
}
