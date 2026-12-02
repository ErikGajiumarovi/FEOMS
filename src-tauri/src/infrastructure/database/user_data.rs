use super::{database_error, query_rows, DeviceDatabase};
use crate::{
    application::store::{
        validate_position, ItemMove, StoredPlaylist, StoredPlaylistItem, StoredPlaylistSummary,
        UserDataStore, ARTWORK_CACHE_BYTES, INVALID_PLAYLIST_POSITION, UNKNOWN_PLAYLIST,
        UNKNOWN_PLAYLIST_ITEM,
    },
    domain::{AudioSettings, Bookmark, ResumeState},
};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{de::DeserializeOwned, Serialize};

pub(super) const SCHEMA_V2: &str = "
    CREATE TABLE user_preferences (
        key TEXT PRIMARY KEY NOT NULL,
        value TEXT NOT NULL
    );
    CREATE TABLE favorites (
        source_key TEXT PRIMARY KEY NOT NULL,
        added_at INTEGER NOT NULL CHECK (added_at >= 0)
    );
    CREATE TABLE playlists (
        id TEXT PRIMARY KEY NOT NULL,
        name TEXT NOT NULL,
        description TEXT,
        created_at INTEGER NOT NULL CHECK (created_at >= 0),
        updated_at INTEGER NOT NULL CHECK (updated_at >= 0)
    );
    CREATE TABLE playlist_items (
        item_id TEXT PRIMARY KEY NOT NULL,
        playlist_id TEXT NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
        position INTEGER NOT NULL CHECK (position >= 0),
        source_key TEXT NOT NULL,
        track_id TEXT NOT NULL,
        added_at INTEGER NOT NULL CHECK (added_at >= 0),
        fallback_title TEXT NOT NULL,
        fallback_artist TEXT,
        fallback_album TEXT
    );
    CREATE INDEX playlist_items_order ON playlist_items (playlist_id, position);
    CREATE TABLE bookmarks (
        id TEXT PRIMARY KEY NOT NULL,
        source_key TEXT NOT NULL,
        track_id TEXT NOT NULL,
        position_secs REAL NOT NULL CHECK (position_secs >= 0),
        label TEXT NOT NULL,
        created_at INTEGER NOT NULL CHECK (created_at >= 0)
    );
    CREATE INDEX bookmarks_track ON bookmarks (source_key, created_at DESC);
    CREATE TABLE artwork_cache (
        cache_key TEXT PRIMARY KEY NOT NULL,
        mime_type TEXT NOT NULL,
        data BLOB NOT NULL,
        accessed_at INTEGER NOT NULL CHECK (accessed_at >= 0),
        access_order INTEGER NOT NULL
    );
    CREATE INDEX artwork_cache_lru ON artwork_cache (accessed_at DESC, access_order DESC);
    CREATE INDEX artwork_cache_access_order ON artwork_cache (access_order);
    CREATE INDEX listening_sessions_source ON listening_sessions (source_key, started_at DESC);
";

impl DeviceDatabase {
    fn preference<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, String> {
        let json: Option<String> = self
            .lock()?
            .query_row(
                "SELECT value FROM user_preferences WHERE key = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()
            .map_err(database_error)?;
        json.map(|json| serde_json::from_str(&json).map_err(database_error))
            .transpose()
    }

    fn save_preference<T: Serialize>(&self, key: &str, value: Option<&T>) -> Result<(), String> {
        let connection = self.lock()?;
        match value {
            Some(value) => {
                let json = serde_json::to_string(value).map_err(database_error)?;
                connection.execute(
                    "INSERT INTO user_preferences (key, value) VALUES (?1, ?2)
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    params![key, json],
                )
            }
            None => connection.execute("DELETE FROM user_preferences WHERE key = ?1", [key]),
        }
        .map_err(database_error)?;
        Ok(())
    }

    fn edit_playlist(
        &self,
        id: &str,
        now: u64,
        edit: impl FnOnce(&Transaction<'_>) -> Result<(), String>,
    ) -> Result<StoredPlaylist, String> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        let found = transaction
            .execute(
                "UPDATE playlists SET updated_at = ?2 WHERE id = ?1",
                params![id, now],
            )
            .map_err(database_error)?;
        if found == 0 {
            return Err(UNKNOWN_PLAYLIST.into());
        }
        edit(&transaction)?;
        let result = load_playlist(&transaction, id)?.ok_or(UNKNOWN_PLAYLIST)?;
        transaction.commit().map_err(database_error)?;
        Ok(result)
    }
}

fn load_playlist(connection: &Connection, id: &str) -> Result<Option<StoredPlaylist>, String> {
    let playlist = connection
        .query_row(
            "SELECT name, description, created_at, updated_at FROM playlists WHERE id = ?1",
            [id],
            |row| {
                Ok(StoredPlaylist {
                    id: id.into(),
                    name: row.get(0)?,
                    description: row.get(1)?,
                    created_at: row.get(2)?,
                    updated_at: row.get(3)?,
                    items: Vec::new(),
                })
            },
        )
        .optional()
        .map_err(database_error)?;
    let Some(mut playlist) = playlist else {
        return Ok(None);
    };
    playlist.items = query_rows(
        connection,
        "SELECT item_id, source_key, track_id, added_at, fallback_title, fallback_artist,
                fallback_album
         FROM playlist_items WHERE playlist_id = ?1 ORDER BY position",
        [id],
        |row| {
            Ok(StoredPlaylistItem {
                item_id: row.get(0)?,
                source_key: row.get(1)?,
                track_id: row.get(2)?,
                added_at: row.get(3)?,
                fallback_title: row.get(4)?,
                fallback_artist: row.get(5)?,
                fallback_album: row.get(6)?,
            })
        },
    )?;
    Ok(Some(playlist))
}

impl UserDataStore for DeviceDatabase {
    fn get_meta(&self, key: &str) -> Result<Option<String>, String> {
        self.lock()?
            .query_row("SELECT value FROM app_meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(database_error)
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<(), String> {
        self.lock()?
            .execute(
                "INSERT INTO app_meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map(|_| ())
            .map_err(database_error)
    }

    fn load_audio_settings(&self) -> Result<AudioSettings, String> {
        let settings: AudioSettings = self.preference("audio")?.unwrap_or_default();
        Ok(settings.sanitized())
    }

    fn save_audio_settings(&self, settings: &AudioSettings) -> Result<(), String> {
        self.save_preference("audio", Some(&settings.sanitized()))
    }

    fn load_resume_state(&self) -> Result<Option<ResumeState>, String> {
        self.preference("resume")
    }

    fn save_resume_state(&self, state: Option<&ResumeState>) -> Result<(), String> {
        if let Some(state) = state {
            validate_position(state.position_secs)?;
        }
        self.save_preference("resume", state)
    }

    fn list_favorites(&self) -> Result<Vec<(String, u64)>, String> {
        let connection = self.lock()?;
        query_rows(
            &connection,
            "SELECT source_key, added_at FROM favorites ORDER BY added_at DESC, source_key",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    fn set_favorite(
        &self,
        source_key: &str,
        favorite: bool,
        added_at: u64,
    ) -> Result<bool, String> {
        let connection = self.lock()?;
        if favorite {
            connection.execute(
                "INSERT INTO favorites (source_key, added_at) VALUES (?1, ?2)
                 ON CONFLICT (source_key) DO NOTHING",
                params![source_key, added_at],
            )
        } else {
            connection.execute("DELETE FROM favorites WHERE source_key = ?1", [source_key])
        }
        .map_err(database_error)?;
        Ok(favorite)
    }

    fn is_favorite(&self, source_key: &str) -> Result<bool, String> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM favorites WHERE source_key = ?1)",
                [source_key],
                |row| row.get(0),
            )
            .map_err(database_error)
    }

    fn list_playlists(&self) -> Result<Vec<StoredPlaylistSummary>, String> {
        let connection = self.lock()?;
        query_rows(
            &connection,
            "SELECT p.id, p.name, p.description, COUNT(i.item_id), p.created_at, p.updated_at
             FROM playlists p LEFT JOIN playlist_items i ON i.playlist_id = p.id
             GROUP BY p.id ORDER BY p.updated_at DESC, p.id",
            [],
            |row| {
                Ok(StoredPlaylistSummary {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    description: row.get(2)?,
                    track_count: row.get(3)?,
                    created_at: row.get(4)?,
                    updated_at: row.get(5)?,
                })
            },
        )
    }

    fn get_playlist(&self, id: &str) -> Result<Option<StoredPlaylist>, String> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction().map_err(database_error)?;
        load_playlist(&transaction, id)
    }

    fn create_playlist(
        &self,
        id: &str,
        name: &str,
        description: Option<&str>,
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        self.lock()?
            .execute(
                "INSERT INTO playlists (id, name, description, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4)",
                params![id, name, description, now],
            )
            .map_err(database_error)?;
        Ok(StoredPlaylist {
            id: id.into(),
            name: name.into(),
            description: description.map(str::to_owned),
            created_at: now,
            updated_at: now,
            items: Vec::new(),
        })
    }

    fn update_playlist(
        &self,
        id: &str,
        name: &str,
        description: Option<&str>,
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        self.edit_playlist(id, now, |tx| {
            tx.execute(
                "UPDATE playlists SET name = ?2, description = ?3 WHERE id = ?1",
                params![id, name, description],
            )
            .map_err(database_error)?;
            Ok(())
        })
    }

    fn delete_playlist(&self, id: &str) -> Result<bool, String> {
        self.lock()?
            .execute("DELETE FROM playlists WHERE id = ?1", [id])
            .map(|count| count > 0)
            .map_err(database_error)
    }

    fn add_playlist_items(
        &self,
        playlist_id: &str,
        items: &[StoredPlaylistItem],
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        self.edit_playlist(playlist_id, now, |tx| {
            let start: usize = tx
                .query_row(
                    "SELECT COUNT(*) FROM playlist_items WHERE playlist_id = ?1",
                    [playlist_id],
                    |row| row.get(0),
                )
                .map_err(database_error)?;
            let mut insert = tx.prepare(
                "INSERT INTO playlist_items (item_id, playlist_id, position, source_key, track_id,
                    added_at, fallback_title, fallback_artist, fallback_album)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            ).map_err(database_error)?;
            for (offset, item) in items.iter().enumerate() {
                insert
                    .execute(params![
                        item.item_id,
                        playlist_id,
                        start + offset,
                        item.source_key,
                        item.track_id,
                        item.added_at,
                        item.fallback_title,
                        item.fallback_artist,
                        item.fallback_album
                    ])
                    .map_err(database_error)?;
            }
            Ok(())
        })
    }

    fn remove_playlist_item(
        &self,
        playlist_id: &str,
        item_id: &str,
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        self.edit_playlist(playlist_id, now, |tx| {
            let position: usize = tx
                .query_row(
                    "DELETE FROM playlist_items WHERE playlist_id = ?1 AND item_id = ?2
                 RETURNING position",
                    params![playlist_id, item_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(database_error)?
                .ok_or(UNKNOWN_PLAYLIST_ITEM)?;
            tx.execute(
                "UPDATE playlist_items SET position = position - 1
                 WHERE playlist_id = ?1 AND position > ?2",
                params![playlist_id, position],
            )
            .map_err(database_error)?;
            Ok(())
        })
    }

    fn reorder_playlist_item(
        &self,
        playlist_id: &str,
        movement: ItemMove,
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        self.edit_playlist(playlist_id, now, |tx| {
            let count: usize = tx
                .query_row(
                    "SELECT COUNT(*) FROM playlist_items WHERE playlist_id = ?1",
                    [playlist_id],
                    |row| row.get(0),
                )
                .map_err(database_error)?;
            let (from, to) = movement.indices(
                count,
                |id| {
                    tx.query_row(
                        "SELECT position FROM playlist_items WHERE playlist_id = ?1 AND item_id = ?2",
                        params![playlist_id, id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(database_error)
                },
                UNKNOWN_PLAYLIST_ITEM,
                INVALID_PLAYLIST_POSITION,
            )?;
            tx.execute(
                "UPDATE playlist_items SET position = CASE
                    WHEN position = ?2 THEN ?3
                    WHEN ?2 < ?3 THEN position - 1
                    ELSE position + 1 END
                 WHERE playlist_id = ?1 AND position BETWEEN MIN(?2, ?3) AND MAX(?2, ?3)",
                params![playlist_id, from, to],
            )
            .map_err(database_error)?;
            Ok(())
        })
    }

    fn list_bookmarks(&self, source_key: Option<&str>) -> Result<Vec<Bookmark>, String> {
        let connection = self.lock()?;
        query_rows(
            &connection,
            "SELECT id, source_key, track_id, position_secs, label, created_at FROM bookmarks
             WHERE ?1 IS NULL OR source_key = ?1 ORDER BY created_at DESC, id",
            [source_key],
            |row| {
                Ok(Bookmark {
                    id: row.get(0)?,
                    source_key: row.get(1)?,
                    track_id: row.get(2)?,
                    position_secs: row.get(3)?,
                    label: row.get(4)?,
                    created_at: row.get(5)?,
                })
            },
        )
    }

    fn add_bookmark(&self, bookmark: &Bookmark) -> Result<(), String> {
        validate_position(bookmark.position_secs)?;
        self.lock()?
            .execute(
                "INSERT INTO bookmarks (id, source_key, track_id, position_secs, label, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    bookmark.id,
                    bookmark.source_key,
                    bookmark.track_id,
                    bookmark.position_secs,
                    bookmark.label,
                    bookmark.created_at
                ],
            )
            .map_err(database_error)?;
        Ok(())
    }

    fn delete_bookmark(&self, id: &str) -> Result<bool, String> {
        self.lock()?
            .execute("DELETE FROM bookmarks WHERE id = ?1", [id])
            .map(|count| count > 0)
            .map_err(database_error)
    }

    fn get_cached_artwork(
        &self,
        cache_key: &str,
        now: u64,
    ) -> Result<Option<(String, Vec<u8>)>, String> {
        self.lock()?
            .query_row(
                "UPDATE artwork_cache SET accessed_at = ?2,
                access_order = (SELECT COALESCE(MAX(access_order), 0) + 1 FROM artwork_cache)
             WHERE cache_key = ?1 RETURNING mime_type, data",
                params![cache_key, now],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(database_error)
    }

    fn put_cached_artwork(
        &self,
        cache_key: &str,
        mime_type: &str,
        data: &[u8],
        now: u64,
    ) -> Result<(), String> {
        if data.len() > ARTWORK_CACHE_BYTES {
            return Ok(());
        }
        let mut connection = self.lock()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        tx.execute(
            "INSERT INTO artwork_cache (cache_key, mime_type, data, accessed_at, access_order)
             VALUES (?1, ?2, ?3, ?4,
                (SELECT COALESCE(MAX(access_order), 0) + 1 FROM artwork_cache))
             ON CONFLICT (cache_key) DO UPDATE SET mime_type = excluded.mime_type,
                data = excluded.data, accessed_at = excluded.accessed_at,
                access_order = excluded.access_order",
            params![cache_key, mime_type, data, now],
        )
        .map_err(database_error)?;
        tx.execute(
            "DELETE FROM artwork_cache WHERE cache_key IN (
                SELECT cache_key FROM (
                    SELECT cache_key, SUM(LENGTH(data)) OVER
                        (ORDER BY accessed_at DESC, access_order DESC ROWS UNBOUNDED PRECEDING)
                        AS cumulative_bytes
                    FROM artwork_cache
                ) WHERE cumulative_bytes > ?1
            )",
            [ARTWORK_CACHE_BYTES],
        )
        .map_err(database_error)?;
        tx.commit().map_err(database_error)
    }
}
