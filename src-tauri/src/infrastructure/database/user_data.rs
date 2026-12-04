use super::{database_error, query_rows, DeviceDatabase};
use crate::{
    application::store::{
        validate_position, ItemMove, StoredPlaylist, StoredPlaylistItem, StoredPlaylistSummary,
        UserDataStore, ARTWORK_CACHE_BYTES, INVALID_PLAYLIST_POSITION, UNKNOWN_PLAYLIST,
        UNKNOWN_PLAYLIST_ITEM,
    },
    application::user_sync::{self, Change, OrderEdit},
    domain::{AudioSettings, ResumeState},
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

    fn edit_shared_playlist(
        &self,
        id: &str,
        edit: impl FnOnce(&StoredPlaylist) -> Result<Option<Change>, String>,
    ) -> Result<StoredPlaylist, String> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(database_error)?;
        let before = load_playlist(&tx, id)?.ok_or(UNKNOWN_PLAYLIST)?;
        if let Some(change) = edit(&before)? {
            self.record(&tx, change, false)?;
        }
        let after = load_playlist(&tx, id)?.ok_or(UNKNOWN_PLAYLIST)?;
        tx.commit().map_err(database_error)?;
        Ok(after)
    }

    fn commit_change(&self, change: Change) -> Result<(), String> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(database_error)?;
        self.record(&tx, change, false)?;
        tx.commit().map_err(database_error)
    }
}

pub(super) fn load_playlist(
    connection: &Connection,
    id: &str,
) -> Result<Option<StoredPlaylist>, String> {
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

fn insert_playlist_items(
    tx: &Transaction<'_>,
    playlist_id: &str,
    items: &[StoredPlaylistItem],
    start: usize,
) -> Result<(), String> {
    let mut insert = tx
        .prepare(
            "INSERT INTO playlist_items (item_id, playlist_id, position, source_key, track_id,
            added_at, fallback_title, fallback_artist, fallback_album)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )
        .map_err(database_error)?;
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
        let mut settings: AudioSettings = self.preference("audio")?.unwrap_or_default();
        self.merged_controls(&mut settings)?;
        Ok(settings.sanitized())
    }

    fn save_audio_settings(&self, settings: &AudioSettings) -> Result<(), String> {
        let mut settings = settings.sanitized();
        if self.personal_profile()?.identity().is_some() {
            let device: AudioSettings = self.preference("audio")?.unwrap_or_default();
            settings.repeat_mode = device.repeat_mode;
            settings.shuffle = device.shuffle;
        }
        self.save_preference("audio", Some(&settings))
    }

    fn save_audio_controls(&self, settings: &AudioSettings, change: Change) -> Result<(), String> {
        let profile = self.personal_profile()?;
        if profile.identity().is_some() {
            profile.commit_change(change)
        } else {
            self.save_preference("audio", Some(&settings.sanitized()))
        }
    }

    fn load_resume_state(&self) -> Result<Option<ResumeState>, String> {
        self.personal_profile()?.preference("resume")
    }

    fn load_resume_state_for_track(&self, source_key: &str) -> Result<Option<ResumeState>, String> {
        self.profile_for_track(source_key)?.preference("resume")
    }

    fn save_resume_state(&self, state: Option<&ResumeState>) -> Result<(), String> {
        if let Some(state) = state {
            validate_position(state.position_secs)?;
        }
        let profile = match state {
            Some(state) => self.profile_for_track(&state.source_key)?,
            None => self.personal_profile()?,
        };
        if let Some(identity) = profile.identity() {
            let mut db = profile.lock()?;
            let tx = db.transaction().map_err(database_error)?;
            let current = tx
                .query_row(
                    "SELECT value FROM user_preferences WHERE key='resume'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(database_error)?;
            let next = state
                .map(serde_json::to_string)
                .transpose()
                .map_err(database_error)?;
            if current != next {
                profile.save_draft(
                    &tx,
                    &format!("resume:{}", identity.installation),
                    &Change::Resume {
                        installation: identity.installation.clone(),
                        state: state.cloned(),
                    },
                )?;
                if let Some(json) = next {
                    tx.execute(
                        "INSERT INTO user_preferences VALUES ('resume',?1)
                        ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                        [json],
                    )
                    .map_err(database_error)?;
                } else {
                    tx.execute("DELETE FROM user_preferences WHERE key='resume'", [])
                        .map_err(database_error)?;
                }
            }
            return tx.commit().map_err(database_error);
        }
        profile.save_preference("resume", state)
    }

    fn list_favorites(&self) -> Result<Vec<(String, u64)>, String> {
        let profile = self.personal_profile()?;
        let connection = profile.lock()?;
        let mut favorites: Vec<(String, u64)> = query_rows(
            &connection,
            "SELECT source_key, added_at FROM favorites ORDER BY added_at DESC, source_key",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        drop(connection);
        if let Some(identity) = profile
            .identity()
            .filter(|_| !std::sync::Arc::ptr_eq(&self.0, &profile.0))
        {
            let local = self.lock()?;
            let rows = query_rows(
                &local,
                "SELECT source_key, added_at FROM favorites",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get(1)?)),
            )?;
            favorites.extend(
                rows.into_iter()
                    .filter(|(key, _)| !user_sync::portable_key(&identity.account, key)),
            );
            favorites.sort_by(|(a, at), (b, bt)| bt.cmp(at).then_with(|| a.cmp(b)));
        }
        Ok(favorites)
    }

    fn set_favorite(
        &self,
        source_key: &str,
        favorite: bool,
        added_at: u64,
    ) -> Result<bool, String> {
        let profile = self.profile_for_track(source_key)?;
        if profile.identity().is_some() {
            profile.commit_change(Change::Favorite {
                source: source_key.into(),
                value: favorite,
                at: added_at,
            })?;
            return Ok(favorite);
        }
        let connection = profile.lock()?;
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
        let profile = self.profile_for_track(source_key)?;
        let db = profile.lock()?;
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM favorites WHERE source_key = ?1)",
            [source_key],
            |row| row.get(0),
        )
        .map_err(database_error)
    }

    fn list_playlists(&self) -> Result<Vec<StoredPlaylistSummary>, String> {
        let profile = self.personal_profile()?;
        let connection = profile.lock()?;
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
        let profile = self.personal_profile()?;
        let mut connection = profile.lock()?;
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
        self.create_playlist_with_items(id, name, description, &[], now)
    }

    fn create_playlist_with_items(
        &self,
        id: &str,
        name: &str,
        description: Option<&str>,
        items: &[StoredPlaylistItem],
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        let profile = self.personal_profile()?;
        let mut db = profile.lock()?;
        let tx = db.transaction().map_err(database_error)?;
        if profile.identity().is_some() {
            if load_playlist(&tx, id)?.is_some() {
                return Err("Плейлист уже существует.".into());
            }
            profile.record(
                &tx,
                Change::Playlist {
                    id: id.into(),
                    name: Some(name.into()),
                    description: description.map(str::to_owned),
                    description_changed: true,
                    created: now,
                    updated: now,
                },
                false,
            )?;
            if !items.is_empty() {
                profile.record(
                    &tx,
                    Change::PlaylistOrder {
                        id: id.into(),
                        updated: now,
                        edit: OrderEdit::Add {
                            items: items.to_vec(),
                        },
                    },
                    false,
                )?;
            }
        } else {
            tx.execute(
                "INSERT INTO playlists (id, name, description, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![id, name, description, now],
            )
            .map_err(database_error)?;
            insert_playlist_items(&tx, id, items, 0)?;
        }
        let playlist = load_playlist(&tx, id)?.ok_or(UNKNOWN_PLAYLIST)?;
        tx.commit().map_err(database_error)?;
        Ok(playlist)
    }

    fn update_playlist(
        &self,
        id: &str,
        name: &str,
        description: Option<&str>,
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        let profile = self.personal_profile()?;
        if profile.identity().is_some() {
            return profile.edit_shared_playlist(id, |playlist| {
                let name = (playlist.name != name).then(|| name.to_owned());
                let description_changed = playlist.description.as_deref() != description;
                Ok(
                    (name.is_some() || description_changed).then_some(Change::Playlist {
                        id: id.into(),
                        name,
                        description: description.map(str::to_owned),
                        description_changed,
                        created: playlist.created_at,
                        updated: now,
                    }),
                )
            });
        }
        profile.edit_playlist(id, now, |tx| {
            tx.execute(
                "UPDATE playlists SET name = ?2, description = ?3 WHERE id = ?1",
                params![id, name, description],
            )
            .map_err(database_error)?;
            Ok(())
        })
    }

    fn delete_playlist(&self, id: &str) -> Result<bool, String> {
        let profile = self.personal_profile()?;
        let mut db = profile.lock()?;
        if profile.identity().is_some() {
            let tx = db.transaction().map_err(database_error)?;
            let exists = load_playlist(&tx, id)?.is_some();
            if exists {
                profile.record(&tx, Change::DeletePlaylist { id: id.into() }, false)?;
            }
            tx.commit().map_err(database_error)?;
            return Ok(exists);
        }
        db.execute("DELETE FROM playlists WHERE id = ?1", [id])
            .map(|count| count > 0)
            .map_err(database_error)
    }

    fn toggle_favorite(
        &self,
        source_key: &str,
        at: u64,
        request_id: Option<&str>,
    ) -> Result<bool, String> {
        let profile = self.profile_for_track(source_key)?;
        if profile.identity().is_none() {
            return self.set_favorite(source_key, !self.is_favorite(source_key)?, at);
        }
        if request_id.is_some_and(|id| uuid::Uuid::parse_str(id).is_err()) {
            return Err("Идентификатор запроса должен быть UUID.".into());
        }
        let mut db = profile.lock()?;
        let tx = db.transaction().map_err(database_error)?;
        if let Some(id) = request_id {
            let previous: Option<(String, bool)> = tx
                .query_row(
                    "SELECT source,result FROM sync_requests WHERE id=?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(database_error)?;
            if let Some((source, value)) = previous {
                return if source == source_key {
                    Ok(value)
                } else {
                    Err("UUID уже связан с другим запросом.".into())
                };
            }
        }
        let current: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM favorites WHERE source_key=?1)",
                [source_key],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        let value = !current;
        profile.record(
            &tx,
            Change::Favorite {
                source: source_key.into(),
                value,
                at,
            },
            false,
        )?;
        if let Some(id) = request_id {
            tx.execute(
                "INSERT INTO sync_requests VALUES (?1,?2,?3)",
                params![id, source_key, value],
            )
            .map_err(database_error)?;
        }
        tx.commit().map_err(database_error)?;
        Ok(value)
    }

    fn add_playlist_items(
        &self,
        playlist_id: &str,
        items: &[StoredPlaylistItem],
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        let profile = self.personal_profile()?;
        if let Some(identity) = profile.identity() {
            if items
                .iter()
                .any(|item| !user_sync::portable_key(&identity.account, &item.source_key))
            {
                return Err(
                    "Общие плейлисты принимают треки из Google Drive этого аккаунта.".into(),
                );
            }
            return profile.edit_shared_playlist(playlist_id, |_| {
                Ok((!items.is_empty()).then(|| Change::PlaylistOrder {
                    id: playlist_id.into(),
                    updated: now,
                    edit: OrderEdit::Add {
                        items: items.to_vec(),
                    },
                }))
            });
        }
        profile.edit_playlist(playlist_id, now, |tx| {
            let start: usize = tx
                .query_row(
                    "SELECT COUNT(*) FROM playlist_items WHERE playlist_id = ?1",
                    [playlist_id],
                    |row| row.get(0),
                )
                .map_err(database_error)?;
            insert_playlist_items(tx, playlist_id, items, start)
        })
    }

    fn remove_playlist_item(
        &self,
        playlist_id: &str,
        item_id: &str,
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        let profile = self.personal_profile()?;
        if profile.identity().is_some() {
            return profile.edit_shared_playlist(playlist_id, |playlist| {
                if !playlist.items.iter().any(|item| item.item_id == item_id) {
                    return Err(UNKNOWN_PLAYLIST_ITEM.into());
                }
                Ok(Some(Change::PlaylistOrder {
                    id: playlist_id.into(),
                    updated: now,
                    edit: OrderEdit::Remove {
                        item: item_id.into(),
                    },
                }))
            });
        }
        profile.edit_playlist(playlist_id, now, |tx| {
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
        let profile = self.personal_profile()?;
        if profile.identity().is_some() {
            return profile.edit_shared_playlist(playlist_id, |playlist| {
                let mut order: Vec<_> = playlist
                    .items
                    .iter()
                    .map(|item| item.item_id.clone())
                    .collect();
                let (from, to) = movement.indices(
                    order.len(),
                    |id| Ok(order.iter().position(|item| item == id)),
                    UNKNOWN_PLAYLIST_ITEM,
                    INVALID_PLAYLIST_POSITION,
                )?;
                if from == to {
                    return Ok(None);
                }
                let item = order.remove(from);
                Ok(Some(Change::PlaylistOrder {
                    id: playlist_id.into(),
                    updated: now,
                    edit: OrderEdit::Move {
                        item,
                        before: order.get(to).cloned(),
                    },
                }))
            });
        }
        profile.edit_playlist(playlist_id, now, |tx| {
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
