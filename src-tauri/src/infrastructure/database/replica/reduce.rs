use super::{database_error, decode, encode, query_rows, DeviceDatabase};
use crate::application::{
    store::StoredPlaylistItem,
    user_sync::{is_hash, portable_key, Change, Operation, OrderEdit},
};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;
use uuid::Uuid;

pub(super) fn validate(account: &str, change: &Change) -> Result<(), String> {
    let id_ok = |id: &str| Uuid::parse_str(id).is_ok();
    let track_ok = |source: &str, id: &str| {
        portable_key(account, source)
            && source.strip_prefix("drive:") == Some(id.replace('\\', "/").as_str())
    };
    let text_ok = |text: &str| text.len() <= 64 * 1024;
    let int_ok = |value: u64| value <= i64::MAX as u64;
    let position_ok = |position: f64| position.is_finite() && position >= 0.0;
    let valid = match change {
        Change::Listen {
            id,
            source,
            track,
            started_at,
            milliseconds,
        } => {
            id_ok(id)
                && track_ok(source, &track.id)
                && int_ok(*started_at)
                && *milliseconds > 0
                && int_ok(*milliseconds)
        }
        Change::DeleteListens { ids } => {
            !ids.is_empty()
                && ids.iter().all(|id| id_ok(id))
                && ids.windows(2).all(|ids| ids[0] < ids[1])
        }
        Change::Favorite { source, at, .. } => portable_key(account, source) && int_ok(*at),
        Change::Playlist {
            id,
            name,
            description,
            created,
            updated,
            ..
        } => {
            id_ok(id)
                && name
                    .as_deref()
                    .is_none_or(|name| !name.trim().is_empty() && text_ok(name))
                && description.as_deref().is_none_or(text_ok)
                && int_ok(*created)
                && int_ok(*updated)
        }
        Change::DeletePlaylist { id } | Change::LegacyDeleteBookmark { id } => id_ok(id),
        Change::PlaylistOrder { id, updated, edit } => {
            id_ok(id)
                && int_ok(*updated)
                && match edit {
                    OrderEdit::Add { items } => {
                        !items.is_empty()
                            && items.iter().all(|item| {
                                id_ok(&item.item_id)
                                    && track_ok(&item.source_key, &item.track_id)
                                    && text_ok(&item.fallback_title)
                                    && item.fallback_artist.as_deref().is_none_or(text_ok)
                                    && item.fallback_album.as_deref().is_none_or(text_ok)
                                    && int_ok(item.added_at)
                            })
                    }
                    OrderEdit::Move { item, before } => {
                        id_ok(item) && before.as_deref().is_none_or(id_ok)
                    }
                    OrderEdit::Remove { item } => id_ok(item),
                }
        }
        Change::LegacyBookmark { bookmark } => {
            id_ok(&bookmark.id)
                && track_ok(&bookmark.source_key, &bookmark.track_id)
                && position_ok(bookmark.position_secs)
                && text_ok(&bookmark.label)
                && int_ok(bookmark.created_at)
        }
        Change::Retired { sha256 } => is_hash(sha256),
        Change::Resume {
            installation,
            state,
        } => {
            id_ok(installation)
                && state.as_ref().is_none_or(|state| {
                    track_ok(&state.source_key, &state.track_id)
                        && position_ok(state.position_secs)
                        && int_ok(state.updated_at)
                })
        }
        Change::Controls { legacy_speed, .. } => {
            legacy_speed.is_none_or(|speed| speed.is_finite() && (0.5..=2.0).contains(&speed))
        }
    };
    if valid {
        Ok(())
    } else {
        Err("Некорректная операция личной синхронизации.".into())
    }
}

fn record_rank(db: &Connection, kind: &str, id: &str, rank: &str) -> Result<bool, String> {
    db.execute(
        "INSERT INTO sync_rank VALUES (?1,?2,?3)
        ON CONFLICT(kind,id) DO UPDATE SET rank=excluded.rank WHERE excluded.rank > sync_rank.rank",
        params![kind, id, rank],
    )
    .map(|changed| changed != 0)
    .map_err(database_error)
}

fn record_deleted(db: &Connection, kind: &str, id: &str) -> Result<(), String> {
    db.execute(
        "INSERT OR IGNORE INTO sync_deleted VALUES (?1,?2)",
        params![kind, id],
    )
    .map(|_| ())
    .map_err(database_error)
}

pub(super) fn is_deleted(db: &Connection, kind: &str, id: &str) -> Result<bool, String> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_deleted WHERE kind=?1 AND id=?2)",
        params![kind, id],
        |row| row.get(0),
    )
    .map_err(database_error)
}

fn set_field(
    db: &Connection,
    kind: &str,
    id: &str,
    value: Option<&str>,
    rank: &str,
) -> Result<(), String> {
    if record_rank(db, kind, id, rank)? {
        db.execute(
            "INSERT INTO sync_fields VALUES (?1,?2,?3)
            ON CONFLICT(kind,id) DO UPDATE SET value=excluded.value",
            params![kind, id, value],
        )
        .map_err(database_error)?;
    }
    Ok(())
}

fn field(db: &Connection, kind: &str, id: &str) -> Result<Option<String>, String> {
    db.query_row(
        "SELECT value FROM sync_fields WHERE kind=?1 AND id=?2",
        params![kind, id],
        |row| row.get(0),
    )
    .optional()
    .map(|value| value.flatten())
    .map_err(database_error)
}

fn playlist_dates(
    db: &Connection,
    id: &str,
    created: Option<u64>,
    updated: u64,
) -> Result<(Option<u64>, u64), String> {
    db.query_row("INSERT INTO sync_playlist_dates VALUES (?1,?2,?3)
        ON CONFLICT(id) DO UPDATE SET
        created=COALESCE(MIN(sync_playlist_dates.created,excluded.created),sync_playlist_dates.created,excluded.created),
        updated=MAX(sync_playlist_dates.updated,excluded.updated)
        RETURNING created,updated", params![id,created,updated],
        |row| Ok((row.get(0)?,row.get(1)?))).map_err(database_error)
}

pub(super) fn apply(
    db: &Connection,
    op: &Operation,
    local_installation: &str,
) -> Result<(), String> {
    let rank = op.rank();
    match &op.change {
        Change::Listen {
            id,
            source,
            track,
            started_at,
            milliseconds,
        } => {
            if !is_deleted(db, "listen", id)? {
                let mut track = (**track).clone();
                track.id = track.id.replace('\\', "/");
                super::super::listening::write_checkpoint(
                    db,
                    id,
                    source,
                    &track,
                    *started_at,
                    *milliseconds,
                )?;
                if record_rank(db, "listen", id, &rank)? {
                    db.execute(
                        "UPDATE listening_sessions SET track_metadata=?2 WHERE session_id=?1",
                        params![id, serde_json::to_string(&track).map_err(database_error)?],
                    )
                    .map_err(database_error)?;
                }
            }
        }
        Change::DeleteListens { ids } => {
            let mut wipe = db
                .prepare_cached("DELETE FROM listening_sessions WHERE session_id=?1")
                .map_err(database_error)?;
            let mut pending = db
                .prepare_cached("DELETE FROM sync_drafts WHERE id=?1")
                .map_err(database_error)?;
            let mut marker = db
                .prepare_cached("INSERT OR IGNORE INTO sync_deleted VALUES ('listen',?1)")
                .map_err(database_error)?;
            for id in ids {
                marker.execute([id]).map_err(database_error)?;
                wipe.execute([id]).map_err(database_error)?;
                pending.execute([id]).map_err(database_error)?;
            }
        }
        Change::Favorite { source, value, at } => {
            if record_rank(db, "favorite", source, &rank)? {
                if *value {
                    db.execute(
                        "INSERT INTO favorites VALUES (?1,?2) ON CONFLICT(source_key)
                        DO UPDATE SET added_at=excluded.added_at",
                        params![source, at],
                    )
                } else {
                    db.execute("DELETE FROM favorites WHERE source_key=?1", [source])
                }
                .map_err(database_error)?;
            }
        }
        Change::Playlist {
            id,
            name,
            description,
            description_changed,
            created,
            updated,
        } => {
            if is_deleted(db, "playlist", id)? {
                return Ok(());
            }
            let (earliest, latest) = playlist_dates(db, id, Some(*created), *updated)?;
            if let Some(name) = name {
                set_field(db, "playlist_name", id, Some(name), &rank)?;
            }
            if *description_changed {
                set_field(
                    db,
                    "playlist_description",
                    id,
                    description.as_deref(),
                    &rank,
                )?;
            }
            if let Some(name) = field(db, "playlist_name", id)? {
                let description = field(db, "playlist_description", id)?;
                db.execute("INSERT INTO playlists VALUES (?1,?2,?3,?4,?5)
                    ON CONFLICT(id) DO UPDATE SET name=excluded.name, description=excluded.description,
                    created_at=MIN(playlists.created_at,excluded.created_at),
                    updated_at=MAX(playlists.updated_at,excluded.updated_at)",
                    params![id,name,description,earliest.unwrap_or(*created),latest]).map_err(database_error)?;
                rebuild_order(db, id)?;
            }
        }
        Change::DeletePlaylist { id } => {
            record_deleted(db, "playlist", id)?;
            db.execute("DELETE FROM playlists WHERE id=?1", [id])
                .map_err(database_error)?;
            db.execute("DELETE FROM sync_order WHERE playlist=?1", [id])
                .map_err(database_error)?;
        }
        Change::PlaylistOrder { id, updated, edit } => {
            if !is_deleted(db, "playlist", id)? {
                let (_, latest) = playlist_dates(db, id, None, *updated)?;
                db.execute(
                    "INSERT INTO sync_order VALUES (?1,?2,?3)",
                    params![id, rank, encode(edit)?],
                )
                .map_err(database_error)?;
                let found = db
                    .execute(
                        "UPDATE playlists SET updated_at=MAX(updated_at,?2) WHERE id=?1",
                        params![id, latest],
                    )
                    .map_err(database_error)?;
                if found != 0 {
                    rebuild_order(db, id)?;
                }
            }
        }
        Change::LegacyBookmark { .. }
        | Change::LegacyDeleteBookmark { .. }
        | Change::Retired { .. } => {}
        Change::Resume {
            installation,
            state,
        } => {
            if record_rank(db, "resume", installation, &rank)? {
                match state {
                    Some(state) => db.execute(
                        "INSERT INTO sync_resume VALUES (?1,?2)
                        ON CONFLICT(device) DO UPDATE SET state=excluded.state",
                        params![
                            installation,
                            serde_json::to_string(state).map_err(database_error)?
                        ],
                    ),
                    None => db.execute("DELETE FROM sync_resume WHERE device=?1", [installation]),
                }
                .map_err(database_error)?;
                if installation == local_installation
                    && super::meta(db, super::RESUME_DRAFT_CLOCK)?
                        .and_then(|value| value.parse::<u64>().ok())
                        .is_none_or(|draft| draft <= op.clock)
                {
                    use_resume_checkpoint(db, installation)?;
                }
            }
        }
        Change::Controls {
            repeat, shuffle, ..
        } => {
            if let Some(repeat) = repeat {
                set_field(
                    db,
                    "controls",
                    "repeat",
                    Some(&serde_json::to_string(repeat).map_err(database_error)?),
                    &rank,
                )?;
            }
            if let Some(shuffle) = shuffle {
                set_field(db, "controls", "shuffle", Some(&shuffle.to_string()), &rank)?;
            }
        }
    }
    Ok(())
}

pub(super) fn use_resume_checkpoint(db: &Connection, installation: &str) -> Result<(), String> {
    db.execute("DELETE FROM user_preferences WHERE key='resume'", [])
        .map_err(database_error)?;
    db.execute(
        "INSERT INTO user_preferences SELECT 'resume',state FROM sync_resume WHERE device=?1",
        [installation],
    )
    .map_err(database_error)?;
    Ok(())
}
pub(super) fn controls(
    db: &Connection,
    settings: &mut crate::domain::AudioSettings,
) -> Result<(), String> {
    if let Some(repeat) = field(db, "controls", "repeat")? {
        settings.repeat_mode = decode(repeat.as_bytes())?;
    }
    if let Some(shuffle) = field(db, "controls", "shuffle")? {
        settings.shuffle = decode(shuffle.as_bytes())?;
    }
    Ok(())
}

fn rebuild_order(db: &Connection, playlist: &str) -> Result<(), String> {
    let rows = query_rows(
        db,
        "SELECT bytes FROM sync_order WHERE playlist=?1 ORDER BY rank",
        [playlist],
        |row| row.get::<_, Vec<u8>>(0),
    )?;
    let edits: Vec<OrderEdit> = rows
        .iter()
        .map(|bytes| decode(bytes))
        .collect::<Result<_, _>>()?;
    let deleted: HashSet<_> = edits
        .iter()
        .filter_map(|edit| match edit {
            OrderEdit::Remove { item } => Some(item.as_str()),
            _ => None,
        })
        .collect();
    let mut order: Vec<&StoredPlaylistItem> = Vec::new();
    let mut added = HashSet::new();
    for edit in &edits {
        match edit {
            OrderEdit::Add { items } => {
                order.extend(items.iter().filter(|item| {
                    !deleted.contains(item.item_id.as_str()) && added.insert(item.item_id.as_str())
                }));
            }
            OrderEdit::Move { item, before } if before.as_ref() != Some(item) => {
                if let Some(index) = order.iter().position(|entry| &entry.item_id == item) {
                    let item = order.remove(index);
                    let destination = before
                        .as_ref()
                        .and_then(|anchor| order.iter().position(|entry| &entry.item_id == anchor))
                        .unwrap_or(order.len());
                    order.insert(destination, item);
                }
            }
            _ => {}
        }
    }
    db.execute(
        "DELETE FROM playlist_items WHERE playlist_id=?1",
        [playlist],
    )
    .map_err(database_error)?;
    let mut insert = db.prepare_cached("INSERT INTO playlist_items
        (item_id,playlist_id,position,source_key,track_id,added_at,fallback_title,fallback_artist,fallback_album)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)").map_err(database_error)?;
    for (position, item) in order.into_iter().enumerate() {
        insert
            .execute(params![
                item.item_id,
                playlist,
                position,
                item.source_key,
                item.track_id.replace('\\', "/"),
                item.added_at,
                item.fallback_title,
                item.fallback_artist,
                item.fallback_album
            ])
            .map_err(database_error)?;
    }
    Ok(())
}

impl DeviceDatabase {
    pub(in crate::infrastructure::database) fn delete_shared_listen(
        &self,
        id: &str,
    ) -> Result<bool, String> {
        let mut connection = self.lock()?;
        let tx = connection.transaction().map_err(database_error)?;
        let exists = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM listening_sessions WHERE session_id=?1)",
                [id],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        if exists {
            self.record(
                &tx,
                Change::DeleteListens {
                    ids: vec![id.into()],
                },
                false,
            )?;
        }
        tx.commit().map_err(database_error)?;
        Ok(exists)
    }

    pub(in crate::infrastructure::database) fn has_deleted_listen(
        &self,
        id: &str,
    ) -> Result<bool, String> {
        let profile = self.personal_profile()?;
        if profile.identity().is_none() {
            return Ok(false);
        }
        let connection = profile.lock()?;
        is_deleted(&connection, "listen", id)
    }

    pub(in crate::infrastructure::database) fn merged_controls(
        &self,
        settings: &mut crate::domain::AudioSettings,
    ) -> Result<(), String> {
        let profile = self.personal_profile()?;
        if profile.identity().is_some() {
            let db = profile.lock()?;
            controls(&db, settings)?;
        }
        Ok(())
    }
}
