use super::{
    listening::{ListeningHistory, TrackPlayCounts},
    lock, now_unix,
    playback::{
        find_track, source_prefix, track_source_key, PlaybackContext, PlaybackEvent, QueuedTrack,
    },
    store::{validate_position, ItemMove, StoredPlaylist, StoredPlaylistItem, UNKNOWN_PLAYLIST},
    Command, Reply, Service, Session,
};
use crate::{domain::*, search::search_text};
use base64::{engine::general_purpose::STANDARD, Engine};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const MAX_M3U_BYTES: usize = 48 * 1024;

impl Service {
    pub(crate) fn execute_agent(&self, command: Command) -> Result<Reply, String> {
        match command {
            Command::ImportPlaylistM3u { name, content, .. } => {
                self.import_playlist_m3u(&name, &content, M3uPaths::Indexed)
            }
            other => self.execute(other),
        }
    }

    pub(super) fn catalog_command(&self, command: Command) -> Result<Reply, String> {
        match command {
            Command::GetQueue
            | Command::QueueAdd { .. }
            | Command::QueueRemove { .. }
            | Command::QueueMove { .. }
            | Command::QueueClear => {
                let mut session = lock(&self.session)?;
                self.queue_command(&mut session, command)
            }
            Command::ListeningHistory {
                offset,
                limit,
                query,
            } => {
                let library = self.library_snapshot()?;
                let history = self.history.history_filtered(
                    offset.unwrap_or(0),
                    page_limit(limit),
                    query.as_deref(),
                )?;
                Ok(Reply::ListeningHistory(resolve_history(&library, history)))
            }
            Command::ListeningStats { days, limit } => {
                let library = self.library_snapshot()?;
                let mut stats = self.history.stats(
                    days.map(|days| days.max(1)),
                    limit.unwrap_or(10).clamp(1, 200),
                )?;
                let index = SourceIndex::new(&library);
                for track in &mut stats.top_tracks {
                    track.available_track_id = index.available_track_id(&track.source_key);
                }
                Ok(Reply::ListeningStats(stats))
            }
            Command::DeleteHistoryEntry { session_id } => {
                let mut session = lock(&self.session)?;
                self.reconcile_playback(&mut session, PlaybackEvent::Observe, Instant::now())?;
                let deleted = self.history.delete_session(&session_id)?;
                session.transport.discard_history(Some(&session_id));
                Ok(Reply::Deleted(deleted))
            }
            Command::ClearListeningHistory => {
                let mut session = lock(&self.session)?;
                self.reconcile_playback(&mut session, PlaybackEvent::Observe, Instant::now())?;
                let deleted = self.history.clear_history()?;
                session.transport.discard_history(None);
                Ok(Reply::Cleared(deleted))
            }
            Command::SetFavorite { .. } | Command::ToggleFavorite { .. } => {
                self.favorite_command(command)
            }
            Command::GetTrackArtwork { id, include_data } => self
                .track_artwork(&id, include_data.unwrap_or(true))
                .map(Reply::TrackArtwork),
            Command::GetTrackLyrics { id } => self.track_lyrics(&id).map(Reply::TrackLyrics),
            Command::GetStorageInfo => {
                let library = self.library_snapshot()?;
                self.media.storage_info(&library).map(Reply::StorageInfo)
            }
            Command::ImportPlaylistM3u {
                name,
                content,
                base_dir,
            } => self.import_playlist_m3u(&name, &content, M3uPaths::Desktop(base_dir.as_deref())),
            other => {
                let session = lock(&self.session)?;
                self.library_command(&session.library, other)
            }
        }
    }

    fn library_snapshot(&self) -> Result<Arc<Library>, String> {
        Ok(Arc::clone(&lock(&self.session)?.library))
    }

    pub fn export_listening_history(
        &self,
        query: Option<&str>,
    ) -> Result<ListeningHistory, String> {
        let library = self.library_snapshot()?;
        Ok(resolve_history(
            &library,
            self.history.export_history(query)?,
        ))
    }

    fn queue_command(&self, session: &mut Session, command: Command) -> Result<Reply, String> {
        match command {
            Command::GetQueue => {
                self.reconcile_playback(session, PlaybackEvent::Observe, Instant::now())?;
                return Ok(Reply::Queue(session.queue_state()));
            }
            Command::QueueAdd {
                track_ids,
                position,
            } => {
                let prefix = library_prefix(&session.library)?;
                let items = track_ids
                    .into_iter()
                    .map(|id| {
                        find_track(&session.library, &id)?;
                        Ok(QueuedTrack {
                            item_id: Uuid::new_v4().to_string(),
                            source_key: track_source_key(&prefix, &id),
                            track_id: id,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                let queue = &mut session.transport.up_next;
                match position {
                    QueueInsertPosition::Next => {
                        queue.splice(..0, items);
                    }
                    QueueInsertPosition::End => queue.extend(items),
                }
            }
            Command::QueueRemove { item_id, index } => {
                let queue = &mut session.transport.up_next;
                let index = match item_id {
                    Some(id) => queue.iter().position(|item| item.item_id == id),
                    None => index,
                }
                .filter(|&index| index < queue.len())
                .ok_or("Трек очереди не найден.")?;
                queue.remove(index);
            }
            Command::QueueMove {
                from,
                to,
                item_id,
                delta,
                expected_revision,
            } => {
                session.validate_queue_revision(expected_revision)?;
                let queue = &mut session.transport.up_next;
                let (from, to) = ItemMove {
                    from,
                    to,
                    item_id,
                    delta,
                }
                .indices(
                    queue.len(),
                    |id| Ok(queue.iter().position(|item| item.item_id == id)),
                    "Трек очереди не найден.",
                    "Позиция трека за пределами очереди.",
                )?;
                let item = queue.remove(from);
                queue.insert(to, item);
            }
            Command::QueueClear => session.transport.up_next.clear(),
            _ => unreachable!("queue command"),
        }
        session.transport.state_revision += 1;
        Ok(Reply::Queue(session.queue_state()))
    }

    fn favorite_command(&self, command: Command) -> Result<Reply, String> {
        let mut session = lock(&self.session)?;
        let (id, favorite) = match command {
            Command::SetFavorite { track_id, favorite } => (track_id, Some(favorite)),
            Command::ToggleFavorite { track_id } => (track_id, None),
            _ => unreachable!("favorite command"),
        };
        let source_key = indexed_source_key(&session.library, &id)?;
        let favorite = match favorite {
            Some(favorite) => favorite,
            None => !self.user_data.is_favorite(&source_key)?,
        };
        let added_at = if favorite {
            self.user_data
                .list_favorites()?
                .first()
                .map_or(now_millis(), |(_, latest)| {
                    now_millis().max(latest.saturating_add(1))
                })
        } else {
            now_millis()
        };
        let favorite = self
            .user_data
            .set_favorite(&source_key, favorite, added_at)?;
        session.refresh_current_favorite(&source_key, favorite);
        Ok(Reply::Favorite(favorite))
    }

    fn library_command(&self, library: &Library, command: Command) -> Result<Reply, String> {
        match command {
            Command::GetFavorites => self
                .favorites(&SourceIndex::new(library))
                .map(Reply::Tracks),
            Command::GetSmartPlaylist { kind } => {
                self.smart_playlist(library, kind).map(Reply::Tracks)
            }
            Command::ListAlbums => Ok(Reply::Albums(albums(library))),
            Command::ListArtists => Ok(Reply::Artists(artists(library))),
            Command::ListGenres => Ok(Reply::Genres(genres(library))),
            Command::LibraryQuery {
                query,
                artist,
                album,
                genre,
                codec,
                lossless_only,
                hi_res_only,
                favorites_only,
                sort_by,
                sort_dir,
                offset,
                limit,
            } => {
                let matches = self.query_library(
                    library,
                    LibraryFilter {
                        text: query,
                        artist,
                        album,
                        genre,
                        codec,
                        lossless_only,
                        hi_res_only,
                        favorites_only,
                        sort_by,
                        sort_dir,
                    },
                )?;
                let total = matches.len();
                let offset = offset.unwrap_or(0) as usize;
                let limit = page_limit(limit) as usize;
                let tracks: Vec<_> = matches
                    .into_iter()
                    .skip(offset)
                    .take(limit)
                    .cloned()
                    .collect();
                let end = offset + tracks.len();
                Ok(Reply::LibraryPage(LibraryPage {
                    tracks,
                    total,
                    offset,
                    limit,
                    next_offset: (end < total).then_some(end),
                }))
            }
            Command::ListBookmarks { track_id } => {
                let key = track_id
                    .as_deref()
                    .map(|id| indexed_source_key(library, id))
                    .transpose()?;
                let index = SourceIndex::new(library);
                let bookmarks = self
                    .user_data
                    .list_bookmarks(key.as_deref())?
                    .into_iter()
                    .filter_map(|mut bookmark| {
                        bookmark.track_id = index.by_key.get(&bookmark.source_key)?.id.clone();
                        Some(bookmark)
                    })
                    .collect();
                Ok(Reply::Bookmarks(bookmarks))
            }
            Command::AddBookmark {
                track_id,
                position_secs,
                label,
            } => {
                validate_position(position_secs)?;
                let track = find_track(library, &track_id)?;
                if track.duration_secs.is_some_and(|end| position_secs > end) {
                    return Err("Позиция закладки за пределами трека.".into());
                }
                let bookmark = Bookmark {
                    source_key: indexed_source_key(library, &track_id)?,
                    id: Uuid::new_v4().to_string(),
                    track_id,
                    position_secs,
                    label: label.trim().into(),
                    created_at: now_unix(),
                };
                self.user_data.add_bookmark(&bookmark)?;
                Ok(Reply::Bookmark(bookmark))
            }
            Command::DeleteBookmark { id } => {
                self.user_data.delete_bookmark(&id).map(Reply::Deleted)
            }
            other => self.playlist_command(library, other),
        }
    }

    fn playlist_command(&self, library: &Library, command: Command) -> Result<Reply, String> {
        let store = self.user_data.as_ref();
        let now = now_unix();
        let playlist = match command {
            Command::ListPlaylists => {
                let index = SourceIndex::new(library);
                let summaries = store
                    .list_playlists()?
                    .into_iter()
                    .map(|summary| {
                        let stored = self.stored_playlist(&summary.id)?;
                        let tracks: Vec<_> = stored
                            .items
                            .iter()
                            .filter_map(|item| index.by_key.get(&item.source_key).copied())
                            .collect();
                        Ok(PlaylistSummary {
                            id: summary.id,
                            name: summary.name,
                            description: summary.description,
                            track_count: tracks.len(),
                            total_duration_secs: total_duration(tracks),
                            created_at: summary.created_at,
                            updated_at: summary.updated_at,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                return Ok(Reply::Playlists(summaries));
            }
            Command::GetPlaylist { id } => self.stored_playlist(&id)?,
            Command::CreatePlaylist { name, description } => store.create_playlist(
                &Uuid::new_v4().to_string(),
                playlist_name(&name)?,
                description.as_deref(),
                now,
            )?,
            Command::UpdatePlaylist {
                id,
                name,
                description,
            } => store.update_playlist(&id, playlist_name(&name)?, description.as_deref(), now)?,
            Command::DeletePlaylist { id } => {
                return store.delete_playlist(&id).map(Reply::Deleted)
            }
            Command::AddToPlaylist {
                playlist_id,
                track_ids,
            } => {
                let prefix = library_prefix(library)?;
                let items = track_ids
                    .iter()
                    .map(|id| {
                        let track = find_track(library, id)?;
                        Ok(stored_item(&prefix, track, now))
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                store.add_playlist_items(&playlist_id, &items, now)?
            }
            Command::RemoveFromPlaylist {
                playlist_id,
                item_id,
            } => store.remove_playlist_item(&playlist_id, &item_id, now)?,
            Command::ReorderPlaylist {
                playlist_id,
                from,
                to,
                item_id,
                delta,
            } => store.reorder_playlist_item(
                &playlist_id,
                ItemMove {
                    from,
                    to,
                    item_id,
                    delta,
                },
                now,
            )?,
            Command::ExportPlaylistM3u { playlist_id } => {
                let playlist = self.playlist(library, &playlist_id)?;
                return Ok(Reply::M3uExport(export_m3u(&playlist)));
            }
            _ => unreachable!("playlist command"),
        };
        Ok(Reply::Playlist(resolve_playlist(
            playlist,
            &SourceIndex::new(library),
        )))
    }

    fn stored_playlist(&self, id: &str) -> Result<StoredPlaylist, String> {
        self.user_data
            .get_playlist(id)?
            .ok_or_else(|| UNKNOWN_PLAYLIST.into())
    }

    fn playlist(&self, library: &Library, id: &str) -> Result<Playlist, String> {
        Ok(resolve_playlist(
            self.stored_playlist(id)?,
            &SourceIndex::new(library),
        ))
    }

    pub(super) fn playlist_context(
        &self,
        library: &Library,
        playlist_id: String,
        start_item_id: Option<&str>,
    ) -> Result<(PlaybackContext, Option<usize>), String> {
        let playlist = self.playlist(library, &playlist_id)?;
        let items: Vec<_> = playlist
            .items
            .into_iter()
            .filter(|item| item.available)
            .collect();
        let start = start_item_id
            .map(|id| {
                items
                    .iter()
                    .position(|item| item.item_id == id)
                    .ok_or("Доступный трек плейлиста не найден.")
            })
            .transpose()?;
        let context = PlaybackContext::new(
            PlaybackContextKind::Playlist,
            Some(playlist_id),
            playlist.name,
            items.into_iter().map(|item| item.track_id).collect(),
        );
        Ok((context, start))
    }

    fn favorites(&self, index: &SourceIndex<'_>) -> Result<Vec<Track>, String> {
        Ok(self
            .user_data
            .list_favorites()?
            .into_iter()
            .filter_map(|(key, _)| index.by_key.get(&key).map(|track| (*track).clone()))
            .collect())
    }

    fn smart_playlist(
        &self,
        library: &Library,
        kind: SmartPlaylistKind,
    ) -> Result<Vec<Track>, String> {
        match kind {
            SmartPlaylistKind::Favorites => self.favorites(&SourceIndex::new(library)),
            SmartPlaylistKind::HiResLossless => Ok(library
                .tracks
                .iter()
                .filter(|track| track.is_hi_res())
                .cloned()
                .collect()),
            SmartPlaylistKind::MostPlayed
            | SmartPlaylistKind::RecentlyPlayed
            | SmartPlaylistKind::Unplayed => {
                let counts = self.history.track_play_counts()?;
                let index = SourceIndex::new(library);
                let mut tracks: Vec<_> = library
                    .tracks
                    .iter()
                    .filter_map(|track| {
                        let stats = index.play_count(&counts, track);
                        let include = match kind {
                            SmartPlaylistKind::Unplayed => stats.0 == 0,
                            _ => stats.0 > 0,
                        };
                        include.then_some((track, stats))
                    })
                    .collect();
                if kind != SmartPlaylistKind::Unplayed {
                    tracks.sort_by_cached_key(|(track, (count, total, last))| {
                        let score = match kind {
                            SmartPlaylistKind::MostPlayed => (*count, *total, *last),
                            _ => (*last, *count, *total),
                        };
                        (Reverse(score), search_text(&track.title), &track.id)
                    });
                }
                Ok(tracks.into_iter().map(|(track, _)| track.clone()).collect())
            }
        }
    }

    pub(super) fn resolve_context(
        &self,
        library: &Library,
        kind: PlaybackContextKind,
        id: Option<String>,
        name: Option<String>,
        track_ids: Option<Vec<String>>,
    ) -> Result<PlaybackContext, String> {
        if let Some(tracks) = track_ids {
            let indexed: HashSet<_> = library
                .tracks
                .iter()
                .map(|track| track.id.as_str())
                .collect();
            if tracks.iter().any(|id| !indexed.contains(id.as_str())) {
                return Err("Трек отсутствует в выбранной медиатеке.".into());
            }
            let name = name
                .or_else(|| id.clone())
                .unwrap_or_else(|| context_name(kind).into());
            return Ok(PlaybackContext::new(kind, id, name, tracks));
        }
        let selector = || {
            id.as_deref()
                .or(name.as_deref())
                .ok_or("Укажите название или идентификатор коллекции.")
        };
        let (default_name, tracks): (String, Vec<String>) = match kind {
            PlaybackContextKind::Library => (
                context_name(kind).into(),
                library
                    .tracks
                    .iter()
                    .map(|track| track.id.clone())
                    .collect(),
            ),
            PlaybackContextKind::Album => {
                let key = selector()?;
                let albums = album_groups(library);
                let tracks = albums.get(key).ok_or("Альбом не найден.")?;
                (
                    tracks[0].album.clone().unwrap_or_default(),
                    track_ids_for(tracks.iter().copied()),
                )
            }
            PlaybackContextKind::Artist => {
                let needle = search_text(selector()?.trim());
                let mut matches = library
                    .tracks
                    .iter()
                    .filter_map(|track| {
                        track_artists(track)
                            .find(|(_, key)| *key == needle)
                            .map(|(name, _)| (name, track))
                    })
                    .peekable();
                let title = matches.peek().ok_or("Коллекция не найдена.")?.0;
                (title.into(), track_ids_for(matches.map(|(_, track)| track)))
            }
            PlaybackContextKind::Genre => {
                let needle = search_text(selector()?);
                let mut tracks = library
                    .tracks
                    .iter()
                    .filter(|track| {
                        track_genre(track).is_some_and(|text| search_text(text) == needle)
                    })
                    .peekable();
                let title = tracks
                    .peek()
                    .and_then(|track| track_genre(track))
                    .ok_or("Коллекция не найдена.")?;
                (title.into(), track_ids_for(tracks))
            }
            PlaybackContextKind::Favorites => (
                context_name(kind).into(),
                track_ids_for(self.favorites(&SourceIndex::new(library))?.iter()),
            ),
            PlaybackContextKind::Playlist => {
                let playlist = self.playlist(library, selector()?)?;
                (
                    playlist.name,
                    playlist
                        .items
                        .into_iter()
                        .filter(|item| item.available)
                        .map(|item| item.track_id)
                        .collect(),
                )
            }
            PlaybackContextKind::SmartPlaylist => {
                let selector = selector()?;
                let smart = serde_json::from_value::<SmartPlaylistKind>(serde_json::Value::String(
                    selector.into(),
                ))
                .map_err(|_| "Умный плейлист не найден.")?;
                (
                    smart_playlist_name(smart).into(),
                    track_ids_for(self.smart_playlist(library, smart)?.iter()),
                )
            }
            PlaybackContextKind::Custom => return Err("Укажите треки для этой очереди.".into()),
        };
        Ok(PlaybackContext::new(
            kind,
            id,
            name.unwrap_or(default_name),
            tracks,
        ))
    }

    pub(super) fn library_query_context(
        &self,
        library: &Library,
        filter: LibraryFilter,
        name: Option<String>,
    ) -> Result<PlaybackContext, String> {
        let kind = if filter.favorites_only == Some(true) {
            PlaybackContextKind::Favorites
        } else {
            PlaybackContextKind::Custom
        };
        let name = name.unwrap_or_else(|| match kind {
            PlaybackContextKind::Favorites => context_name(kind).into(),
            _ => "Library results".into(),
        });
        let tracks = track_ids_for(self.query_library(library, filter)?);
        Ok(PlaybackContext::new(kind, None, name, tracks))
    }

    fn query_library<'a>(
        &self,
        library: &'a Library,
        filter: LibraryFilter,
    ) -> Result<Vec<&'a Track>, String> {
        let text_terms: Vec<String> = filter
            .text
            .as_deref()
            .map(search_text)
            .map(|normalized| normalized.split_whitespace().map(str::to_owned).collect())
            .unwrap_or_default();
        let artist = filter.artist.as_deref().map(str::trim).map(search_text);
        let album = filter.album.as_deref().map(search_text);
        let genre = filter.genre.as_deref().map(search_text);
        let codec = filter.codec.as_deref().map(search_text);
        let favorites_only = filter.favorites_only.unwrap_or(false);
        let sort_by = filter.sort_by.unwrap_or(LibrarySortBy::Title);
        let favorites: HashSet<_> = if favorites_only {
            self.user_data
                .list_favorites()?
                .into_iter()
                .map(|(key, _)| key)
                .collect()
        } else {
            HashSet::new()
        };
        let counts = if matches!(
            sort_by,
            LibrarySortBy::RecentlyPlayed | LibrarySortBy::MostPlayed
        ) {
            self.history.track_play_counts()?
        } else {
            HashMap::new()
        };
        let prefix = library_prefix(library).ok();
        let mut matches: Vec<_> = library
            .tracks
            .iter()
            .filter(|track| {
                (!filter.lossless_only.unwrap_or(false) || track.is_lossless())
                    && (!filter.hi_res_only.unwrap_or(false) || track.is_hi_res())
                    && (!favorites_only
                        || prefix.as_ref().is_some_and(|prefix| {
                            favorites.contains(&track_source_key(prefix, &track.id))
                        }))
                    && (text_terms.is_empty() || {
                        let normalized_fields: Vec<String> = searchable_fields(track)
                            .into_iter()
                            .flatten()
                            .map(search_text)
                            .collect();
                        text_terms
                            .iter()
                            .all(|term| normalized_fields.iter().any(|field| field.contains(term)))
                    })
                    && artist.as_ref().is_none_or(|needle| {
                        needle.is_empty() || track_artists(track).any(|(_, key)| key == *needle)
                    })
                    && field_matches(&album, track.album.as_deref())
                    && field_matches(&genre, track.genre.as_deref())
                    && field_matches(&codec, Some(&track.codec))
            })
            .map(|track| QueryMatch {
                track,
                title: search_text(&track.title),
                artist: track_artist(track).map(search_text),
                album: track.album.as_deref().map(search_text),
                counts: prefix
                    .as_ref()
                    .and_then(|prefix| counts.get(&track_source_key(prefix, &track.id)))
                    .copied()
                    .unwrap_or_default(),
            })
            .collect();
        let descending = filter.sort_dir.map_or(
            matches!(
                sort_by,
                LibrarySortBy::Quality | LibrarySortBy::RecentlyPlayed | LibrarySortBy::MostPlayed
            ),
            |dir| dir == SortDirection::Desc,
        );
        matches.sort_by(|a, b| {
            let order = match sort_by {
                LibrarySortBy::Title => a.title.cmp(&b.title),
                LibrarySortBy::Artist => a.artist.cmp(&b.artist),
                LibrarySortBy::Album => a.album.cmp(&b.album),
                LibrarySortBy::Duration => a
                    .track
                    .duration_secs
                    .unwrap_or(0.0)
                    .total_cmp(&b.track.duration_secs.unwrap_or(0.0)),
                LibrarySortBy::Quality => quality(a.track).cmp(&quality(b.track)),
                LibrarySortBy::RecentlyPlayed => a.counts.2.cmp(&b.counts.2),
                LibrarySortBy::MostPlayed => a.counts.0.cmp(&b.counts.0),
            };
            let order = if descending { order.reverse() } else { order };
            order
                .then_with(|| a.title.cmp(&b.title))
                .then_with(|| a.track.id.cmp(&b.track.id))
        });
        Ok(matches.into_iter().map(|item| item.track).collect())
    }

    pub fn resolve_track_path(&self, id: &str) -> Result<PathBuf, String> {
        let library = self.library_snapshot()?;
        self.resolve_from_library(&library, id)
    }

    #[cfg(desktop)]
    pub(crate) fn resolve_playlist_paths(
        &self,
        playlist_id: &str,
    ) -> Result<Vec<(PlaylistItem, PathBuf)>, String> {
        let library = self.library_snapshot()?;
        self.playlist(&library, playlist_id)?
            .items
            .into_iter()
            .filter(|item| item.available)
            .map(|item| {
                let path = self.resolve_from_library(&library, &item.track_id)?;
                Ok((item, path))
            })
            .collect()
    }

    fn resolve_from_library(&self, library: &Library, id: &str) -> Result<PathBuf, String> {
        find_track(library, id)?;
        self.collection.resolve(library_root(library)?, id)
    }

    fn track_artwork(&self, id: &str, include_data: bool) -> Result<TrackArtwork, String> {
        let library = self.library_snapshot()?;
        let track = find_track(&library, id)?;
        let source = indexed_source_key(&library, id)?;
        let path = self.resolve_from_library(&library, id)?;
        let drive_identity = library.drive.as_ref().and_then(|_| {
            self.drive
                .as_ref()?
                .remote
                .track_identity(library.folder.as_deref()?, id)
        });
        let revision =
            match drive_identity {
                Some(identity) => ArtworkRevision::Drive(identity),
                None => {
                    let metadata = fs::metadata(&path).map_err(|error| error.to_string())?;
                    let modified_at = metadata.modified().ok().map(|time| {
                        match time.duration_since(UNIX_EPOCH) {
                            Ok(duration) => duration.as_nanos() as i128,
                            Err(error) => -(error.duration().as_nanos() as i128),
                        }
                    });
                    #[cfg(unix)]
                    let file_identity = {
                        use std::os::unix::fs::MetadataExt;
                        Some((metadata.ino(), metadata.ctime(), metadata.ctime_nsec()))
                    };
                    #[cfg(not(unix))]
                    let file_identity = None;
                    ArtworkRevision::File(metadata.len(), modified_at, file_identity)
                }
            };
        let fingerprint = serde_json::to_vec(&(
            source,
            revision,
            track.file_size_bytes,
            &track.codec,
            track.sample_rate_hz,
            track.bit_depth,
            track.bitrate_bps,
            track.channels,
            track.duration_secs,
        ))
        .map_err(|error| error.to_string())?;
        let key = hex::encode(Sha256::digest(fingerprint));
        let now = now_unix();
        let artwork = match self.user_data.get_cached_artwork(&key, now)? {
            Some(artwork) => Some(artwork),
            None => {
                let artwork = self.media.extract_artwork(&path)?;
                if let Some((mime, data)) = &artwork {
                    self.user_data.put_cached_artwork(&key, mime, data, now)?;
                }
                artwork
            }
        };
        let (mime_type, byte_len, data_base64) = artwork.map_or((None, 0, None), |(mime, data)| {
            (
                Some(mime),
                data.len(),
                include_data.then(|| STANDARD.encode(data)),
            )
        });
        Ok(TrackArtwork {
            track_id: id.into(),
            available: mime_type.is_some(),
            mime_type,
            byte_len,
            data_base64,
        })
    }

    fn track_lyrics(&self, id: &str) -> Result<Option<TrackLyrics>, String> {
        let library = self.library_snapshot()?;
        let path = self.resolve_from_library(&library, id)?;
        let mut lyrics =
            self.media
                .extract_lyrics(&path, library_root(&library)?, library.drive.is_some())?;
        if let Some(lyrics) = &mut lyrics {
            lyrics.track_id = id.into();
        }
        Ok(lyrics)
    }

    fn import_playlist_m3u(
        &self,
        name: &str,
        content: &str,
        paths: M3uPaths<'_>,
    ) -> Result<Reply, String> {
        let name = playlist_name(name)?;
        if content.len() > MAX_M3U_BYTES {
            return Err("Размер плейлиста M3U8 превышает 48 КиБ.".into());
        }
        let library = self.library_snapshot()?;
        let matches = M3uIndex::new(&library);
        let local_paths = match paths {
            M3uPaths::Desktop(base_dir) if cfg!(desktop) => library
                .folder
                .as_deref()
                .and_then(|root| crate::infrastructure::local_files::canonical_local(root).ok())
                .map(|root| (root, base_dir)),
            _ => None,
        };
        let mut items = Vec::new();
        let mut unmatched = 0;
        let mut extinf = None;
        let now = now_unix();
        let prefix = library_prefix(&library).ok();
        for line in content
            .trim_start_matches('\u{feff}')
            .lines()
            .map(str::trim)
        {
            if let Some(info) = line.strip_prefix("#EXTINF:") {
                extinf = info.split_once(',').map(|(_, title)| title.trim());
            } else if !line.is_empty() && !line.starts_with('#') {
                let title = extinf.take();
                let track = local_paths
                    .as_ref()
                    .and_then(|(root, base_dir)| {
                        let id = local_m3u_track_id(line, root, *base_dir)?;
                        matches.files.get(&id).copied()
                    })
                    .or_else(|| matches.resolve(line, title));
                if let Some((track, prefix)) = track.zip(prefix.as_deref()) {
                    items.push(stored_item(prefix, track, now));
                } else {
                    unmatched += 1;
                }
            }
        }
        let id = Uuid::new_v4().to_string();
        self.user_data.create_playlist(&id, name, None, now)?;
        if !items.is_empty() {
            if let Err(error) = self.user_data.add_playlist_items(&id, &items, now) {
                return match self.user_data.delete_playlist(&id) {
                    Ok(_) => Err(error),
                    Err(cleanup) => Err(format!(
                        "{error}. Не удалось удалить незавершённый плейлист: {cleanup}"
                    )),
                };
            }
        }
        Ok(Reply::M3uImportReport(M3uImportReport {
            playlist_id: id,
            playlist_name: name.into(),
            matched: items.len(),
            unmatched,
        }))
    }
}

fn page_limit(limit: Option<u32>) -> u32 {
    limit.unwrap_or(50).clamp(1, 200)
}

fn library_root(library: &Library) -> Result<&Path, String> {
    library
        .folder
        .as_deref()
        .ok_or_else(|| "Выберите папку с музыкой.".into())
}

fn library_prefix(library: &Library) -> Result<String, String> {
    Ok(source_prefix(library, library_root(library)?))
}

fn indexed_source_key(library: &Library, id: &str) -> Result<String, String> {
    find_track(library, id)?;
    Ok(track_source_key(&library_prefix(library)?, id))
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

struct SourceIndex<'a> {
    prefix: Option<String>,
    by_key: HashMap<String, &'a Track>,
}

fn resolve_history(library: &Library, mut history: ListeningHistory) -> ListeningHistory {
    let index = SourceIndex::new(library);
    for entry in &mut history.entries {
        entry.available_track_id = index.available_track_id(&entry.source_key);
    }
    history
}

#[derive(serde::Serialize)]
enum ArtworkRevision {
    Drive((String, String)),
    File(u64, Option<i128>, Option<(u64, i64, i64)>),
}

impl<'a> SourceIndex<'a> {
    fn new(library: &'a Library) -> Self {
        let prefix = library_prefix(library).ok();
        let by_key = prefix.as_ref().map_or_else(HashMap::new, |prefix| {
            library
                .tracks
                .iter()
                .map(|track| (track_source_key(prefix, &track.id), track))
                .collect()
        });
        Self { prefix, by_key }
    }

    fn available_track_id(&self, source_key: &str) -> Option<String> {
        self.by_key.get(source_key).map(|track| track.id.clone())
    }

    fn play_count(&self, counts: &TrackPlayCounts, track: &Track) -> (u64, u64, u64) {
        self.prefix
            .as_ref()
            .and_then(|prefix| counts.get(&track_source_key(prefix, &track.id)))
            .copied()
            .unwrap_or_default()
    }
}

fn playlist_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Укажите название плейлиста.".into());
    }
    Ok(name)
}

fn stored_item(prefix: &str, track: &Track, now: u64) -> StoredPlaylistItem {
    StoredPlaylistItem {
        item_id: Uuid::new_v4().to_string(),
        source_key: track_source_key(prefix, &track.id),
        track_id: track.id.clone(),
        added_at: now,
        fallback_title: track.title.clone(),
        fallback_artist: track.artist.clone(),
        fallback_album: track.album.clone(),
    }
}

fn resolve_playlist(stored: StoredPlaylist, index: &SourceIndex<'_>) -> Playlist {
    Playlist {
        id: stored.id,
        name: stored.name,
        description: stored.description,
        created_at: stored.created_at,
        updated_at: stored.updated_at,
        items: stored
            .items
            .into_iter()
            .map(|item| {
                let track = index.by_key.get(&item.source_key).copied();
                PlaylistItem {
                    item_id: item.item_id,
                    source_key: item.source_key,
                    track_id: track.map_or(item.track_id, |track| track.id.clone()),
                    added_at: item.added_at,
                    available: track.is_some(),
                    track: track.cloned(),
                    fallback_title: item.fallback_title,
                    fallback_artist: item.fallback_artist,
                    fallback_album: item.fallback_album,
                }
            })
            .collect(),
    }
}

fn context_name(kind: PlaybackContextKind) -> &'static str {
    match kind {
        PlaybackContextKind::Library => "Library",
        PlaybackContextKind::Album => "Album",
        PlaybackContextKind::Artist => "Artist",
        PlaybackContextKind::Genre => "Genre",
        PlaybackContextKind::Favorites => "Favorites",
        PlaybackContextKind::Playlist => "Playlist",
        PlaybackContextKind::SmartPlaylist => "Smart Playlist",
        PlaybackContextKind::Custom => "Queue",
    }
}

fn smart_playlist_name(kind: SmartPlaylistKind) -> &'static str {
    match kind {
        SmartPlaylistKind::Favorites => "Favorites",
        SmartPlaylistKind::MostPlayed => "Most Played",
        SmartPlaylistKind::RecentlyPlayed => "Recently Played",
        SmartPlaylistKind::Unplayed => "Unplayed",
        SmartPlaylistKind::HiResLossless => "Hi-Res Lossless",
    }
}

fn track_ids_for<'a>(tracks: impl IntoIterator<Item = &'a Track>) -> Vec<String> {
    tracks.into_iter().map(|track| track.id.clone()).collect()
}

fn nonempty_tag(tag: Option<&str>) -> Option<&str> {
    tag.map(str::trim).filter(|tag| !tag.is_empty())
}

fn track_artist(track: &Track) -> Option<&str> {
    nonempty_tag(track.artist.as_deref()).or_else(|| nonempty_tag(track.album_artist.as_deref()))
}

fn track_artists(track: &Track) -> impl Iterator<Item = (&str, String)> {
    let normalized = |name| nonempty_tag(name).map(|name| (name, search_text(name)));
    let artist = normalized(track.artist.as_deref());
    let album_artist = normalized(track.album_artist.as_deref()).filter(|(_, key)| {
        artist
            .as_ref()
            .is_none_or(|(_, artist_key)| artist_key != key)
    });
    [artist, album_artist].into_iter().flatten()
}

fn track_genre(track: &Track) -> Option<&str> {
    nonempty_tag(track.genre.as_deref())
}

fn album_artist(track: &Track) -> Option<&str> {
    nonempty_tag(track.album_artist.as_deref()).or_else(|| track_artist(track))
}

fn album_key(track: &Track) -> Option<String> {
    let album = nonempty_tag(track.album.as_deref())?;
    // Length-prefix the album so punctuation in the tags cannot collide.
    let album = search_text(album);
    let artist = album_artist(track).map(search_text).unwrap_or_default();
    Some(format!("{}:{album}{artist}", album.len()))
}

fn album_groups(library: &Library) -> BTreeMap<String, Vec<&Track>> {
    let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for track in &library.tracks {
        if let Some(key) = album_key(track) {
            groups.entry(key).or_default().push(track);
        }
    }
    for tracks in groups.values_mut() {
        tracks.sort_by_cached_key(|track| {
            (
                track.disc_number.unwrap_or(1),
                track.track_number.unwrap_or(u32::MAX),
                search_text(&track.title),
                &track.id,
            )
        });
    }
    groups
}

fn total_duration<'a>(tracks: impl IntoIterator<Item = &'a Track>) -> f64 {
    tracks
        .into_iter()
        .filter_map(|track| track.duration_secs)
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .sum()
}

fn albums(library: &Library) -> Vec<AlbumSummary> {
    let mut albums: Vec<_> = album_groups(library)
        .into_iter()
        .map(|(key, tracks)| {
            let first = tracks[0];
            AlbumSummary {
                key,
                title: first.album.clone().unwrap_or_default(),
                artist: album_artist(first).map(str::to_owned),
                year: tracks.iter().find_map(|track| track.year),
                track_count: tracks.len(),
                total_duration_secs: total_duration(tracks.iter().copied()),
                cover_track_id: tracks
                    .iter()
                    .find(|track| track.has_artwork)
                    .map(|track| track.id.clone()),
                lossless: tracks.iter().all(|track| track.is_lossless()),
                hi_res: tracks.iter().all(|track| track.is_hi_res()),
            }
        })
        .collect();
    albums.sort_by_cached_key(|album| {
        (
            search_text(&album.title),
            album.artist.as_deref().map(search_text),
        )
    });
    albums
}

fn tag_groups(library: &Library, tag: fn(&Track) -> Option<&str>) -> BTreeMap<String, Vec<&Track>> {
    let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for track in &library.tracks {
        if let Some(tag) = tag(track) {
            groups.entry(search_text(tag)).or_default().push(track);
        }
    }
    groups
}

fn artists(library: &Library) -> Vec<ArtistSummary> {
    let mut groups = BTreeMap::new();
    for track in &library.tracks {
        for (name, key) in track_artists(track) {
            groups
                .entry(key)
                .or_insert_with(|| (name, Vec::new()))
                .1
                .push(track);
        }
    }
    groups
        .into_values()
        .map(|(name, tracks)| ArtistSummary {
            name: name.into(),
            track_count: tracks.len(),
            album_count: tracks
                .iter()
                .filter_map(|track| album_key(track))
                .collect::<HashSet<_>>()
                .len(),
            total_duration_secs: total_duration(tracks.iter().copied()),
            cover_track_id: tracks
                .iter()
                .find(|track| track.has_artwork)
                .map(|track| track.id.clone()),
        })
        .collect()
}

fn genres(library: &Library) -> Vec<GenreSummary> {
    tag_groups(library, track_genre)
        .into_values()
        .map(|tracks| GenreSummary {
            name: track_genre(tracks[0]).unwrap_or_default().into(),
            track_count: tracks.len(),
            total_duration_secs: total_duration(tracks),
        })
        .collect()
}

pub(super) struct LibraryFilter {
    pub(super) text: Option<String>,
    pub(super) artist: Option<String>,
    pub(super) album: Option<String>,
    pub(super) genre: Option<String>,
    pub(super) codec: Option<String>,
    pub(super) lossless_only: Option<bool>,
    pub(super) hi_res_only: Option<bool>,
    pub(super) favorites_only: Option<bool>,
    pub(super) sort_by: Option<LibrarySortBy>,
    pub(super) sort_dir: Option<SortDirection>,
}

struct QueryMatch<'a> {
    track: &'a Track,
    title: String,
    artist: Option<String>,
    album: Option<String>,
    counts: (u64, u64, u64),
}

fn searchable_fields(track: &Track) -> [Option<&str>; 7] {
    [
        Some(&track.title),
        track.artist.as_deref(),
        track.album.as_deref(),
        track.album_artist.as_deref(),
        track.genre.as_deref(),
        Some(&track.id),
        Some(&track.codec),
    ]
}

fn field_matches(needle: &Option<String>, value: Option<&str>) -> bool {
    needle.as_ref().is_none_or(|needle| {
        needle.is_empty() || value.is_some_and(|field| search_text(field.trim()) == *needle)
    })
}

fn quality(track: &Track) -> (bool, bool, u32, u16, u64) {
    (
        track.is_hi_res(),
        track.is_lossless(),
        track.sample_rate_hz.unwrap_or(0),
        track.bit_depth.unwrap_or(0),
        track.bitrate_bps.unwrap_or(0),
    )
}

fn m3u_text(value: &str) -> String {
    value.replace(['\r', '\n'], " ")
}

pub(crate) fn m3u_filename(name: &str) -> String {
    let name = m3u_text(name).replace(['/', '\\', ':'], "_");
    format!("{}.m3u8", name.trim())
}

pub(crate) fn write_m3u_track(content: &mut String, item: &PlaylistItem, path: &str) {
    use std::fmt::Write;
    let track = item.track.as_ref();
    let title = track.map_or(item.fallback_title.as_str(), |track| track.title.as_str());
    let artist = track
        .and_then(|track| track.artist.as_deref())
        .or(item.fallback_artist.as_deref());
    let display = match artist {
        Some(artist) => format!("{} - {}", m3u_text(artist), m3u_text(title)),
        None => m3u_text(title),
    };
    let duration = track
        .and_then(|track| track.duration_secs)
        .map_or(-1, |seconds| seconds.round() as i64);
    let path_prefix = if path.starts_with('#') { "./" } else { "" };
    let _ = writeln!(content, "#EXTINF:{duration},{display}\n{path_prefix}{path}");
}

fn export_m3u(playlist: &Playlist) -> M3uExport {
    let filename = m3u_filename(&playlist.name);
    let mut content = String::from("#EXTM3U\n");
    let mut track_count = 0;
    for item in &playlist.items {
        let path = m3u_text(&item.track_id);
        let Some(path) = relative_m3u_path(&path) else {
            continue;
        };
        write_m3u_track(&mut content, item, &path);
        track_count += 1;
    }
    M3uExport {
        filename,
        content,
        track_count,
    }
}

fn relative_m3u_path(value: &str) -> Option<String> {
    if value.starts_with(['/', '\\']) || value.contains([':', '\0']) {
        return None;
    }
    let value = value.replace('\\', "/");
    let mut parts = Vec::new();
    for part in value.split('/') {
        match part {
            ".." | "~" => return None,
            "" | "." => {}
            normal => parts.push(normal),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

enum M3uPaths<'a> {
    Indexed,
    Desktop(Option<&'a Path>),
}

fn local_m3u_track_id(value: &str, root: &Path, base_dir: Option<&Path>) -> Option<String> {
    use crate::infrastructure::local_files::canonical_local;

    if value.contains("://") || value.contains('\0') {
        return None;
    }
    let entry = Path::new(value);
    let base = if entry.is_absolute() {
        None
    } else {
        if entry.has_root() || matches!(entry.components().next(), Some(Component::Prefix(_))) {
            return None;
        }
        Some(base_dir.filter(|base| base.is_absolute())?)
    };
    #[cfg(not(windows))]
    let candidate = base.map_or_else(|| entry.to_owned(), |base| base.join(entry));
    #[cfg(windows)]
    let candidate = {
        // Windows local availability checks reject parent components. Verify
        // each traversed directory before removing a parent component.
        let mut normalized = PathBuf::new();
        for part in base
            .into_iter()
            .flat_map(Path::components)
            .chain(entry.components())
        {
            if part == Component::ParentDir {
                if !canonical_local(&normalized).ok()?.is_dir() || !normalized.pop() {
                    return None;
                }
            } else {
                normalized.push(part.as_os_str());
            }
        }
        normalized
    };
    let path = canonical_local(&candidate).ok()?;
    let relative = path.strip_prefix(root).ok()?.to_str()?;
    (!relative.is_empty()).then(|| relative.replace(std::path::MAIN_SEPARATOR, "/"))
}

#[derive(Default)]
struct M3uIndex<'a> {
    files: HashMap<String, &'a Track>,
    relative: HashMap<String, Option<&'a Track>>,
    filenames: HashMap<String, Option<&'a Track>>,
    stems: HashMap<String, Option<&'a Track>>,
    titles: HashMap<String, Option<&'a Track>>,
}

impl<'a> M3uIndex<'a> {
    fn new(library: &'a Library) -> Self {
        let mut index = Self::default();
        for track in &library.tracks {
            let id = track.id.replace(std::path::MAIN_SEPARATOR, "/");
            index.files.insert(id, track);
            let sanitized = m3u_text(&track.id);
            if let Some(path) = relative_m3u_path(&sanitized) {
                let filename = path.rsplit('/').next().unwrap_or(&path);
                index_m3u_value(&mut index.filenames, search_text(filename), track);
                if let Some(stem) = Path::new(filename)
                    .file_stem()
                    .and_then(|value| value.to_str())
                {
                    index_m3u_value(&mut index.stems, search_text(stem), track);
                }
                index_m3u_value(&mut index.relative, path, track);
            }
            let title = m3u_text(&track.title);
            index_m3u_value(&mut index.titles, search_text(title.trim()), track);
            if let Some(artist) = track_artist(track) {
                let metadata = format!("{} - {}", m3u_text(artist), title);
                index_m3u_value(&mut index.titles, search_text(metadata.trim()), track);
            }
        }
        index
    }

    fn resolve(&self, input: &str, extinf: Option<&str>) -> Option<&'a Track> {
        let path = relative_m3u_path(input)?;
        let filename = path.rsplit('/').next()?;
        let stem = Path::new(filename).file_stem()?.to_str()?;
        self.relative
            .get(&path)
            .copied()
            .flatten()
            .or_else(|| {
                self.filenames
                    .get(&search_text(filename))
                    .copied()
                    .flatten()
            })
            .or_else(|| self.stems.get(&search_text(stem)).copied().flatten())
            .or_else(|| self.titles.get(&search_text(extinf?)).copied().flatten())
    }
}

fn index_m3u_value<'a>(
    map: &mut HashMap<String, Option<&'a Track>>,
    key: String,
    track: &'a Track,
) {
    map.entry(key)
        .and_modify(|existing| {
            if existing.is_some_and(|existing| existing.id != track.id) {
                *existing = None;
            }
        })
        .or_insert(Some(track));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::ports::{Audio, Collection, MediaInspector};
    use crate::DeviceDatabase;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestCollection(Library);

    impl Collection for TestCollection {
        fn load(&self) -> Result<Library, String> {
            Ok(self.0.clone())
        }
        fn scan(&self, root: &Path) -> Result<Library, String> {
            Ok(Library {
                folder: Some(root.into()),
                ..self.0.clone()
            })
        }
        fn save(&self, _: &Library) -> Result<(), String> {
            Ok(())
        }
        fn resolve(&self, root: &Path, id: &str) -> Result<PathBuf, String> {
            Ok(root.join(id))
        }
    }

    #[derive(Default)]
    struct TestAudio(Playback);

    impl Audio for TestAudio {
        fn play(&mut self, id: &str, _: &Path) -> Result<(), String> {
            self.0 = Playback {
                track_id: Some(id.into()),
                phase: Phase::Playing,
                ..Playback::default()
            };
            Ok(())
        }
        fn pause(&mut self) -> Result<(), String> {
            self.0.phase = Phase::Paused;
            Ok(())
        }
        fn resume(&mut self) -> Result<(), String> {
            self.0.phase = Phase::Playing;
            Ok(())
        }
        fn stop(&mut self) -> Result<(), String> {
            self.0 = Playback::default();
            Ok(())
        }
        fn state(&mut self) -> Playback {
            self.0.clone()
        }
    }

    #[derive(Default)]
    struct TestMedia(AtomicUsize);

    impl MediaInspector for TestMedia {
        fn extract_artwork(&self, path: &Path) -> Result<Option<(String, Vec<u8>)>, String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            let data = fs::read(path).map_err(|error| error.to_string())?;
            Ok(Some(("image/png".into(), data)))
        }

        fn extract_lyrics(
            &self,
            path: &Path,
            root: &Path,
            is_drive: bool,
        ) -> Result<Option<TrackLyrics>, String> {
            assert!(path.starts_with(root));
            assert!(!is_drive);
            Ok(Some(TrackLyrics {
                track_id: String::new(),
                synced: false,
                lines: vec![],
                plain: "words".into(),
                source: "embedded".into(),
            }))
        }

        fn storage_info(&self, library: &Library) -> Result<StorageInfo, String> {
            Ok(StorageInfo {
                track_count: library.tracks.len(),
                ..StorageInfo::default()
            })
        }
    }

    const FIRST: &str = "disc1/one.flac";
    const SECOND: &str = "disc2/two.flac";
    const THIRD: &str = "three.mp3";

    struct CatalogFixture {
        service: Service,
        media: Arc<TestMedia>,
        music: PathBuf,
        _profile: tempfile::TempDir,
    }

    impl CatalogFixture {
        fn new() -> Self {
            let profile = tempfile::tempdir().unwrap();
            let db = Arc::new(DeviceDatabase::open(profile.path()).unwrap());
            let media = Arc::new(TestMedia::default());
            let music = profile.path().join("music");
            let set = Track {
                artist: Some("Björk".into()),
                album: Some("Альбом Ё".into()),
                genre: Some("Electronic".into()),
                ..Track::default()
            };
            let tracks = vec![
                Track {
                    id: SECOND.into(),
                    title: "Трёх\r\nстрочный".into(),
                    track_number: Some(1),
                    disc_number: Some(2),
                    codec: "FLAC".into(),
                    sample_rate_hz: Some(192_000),
                    duration_secs: Some(32.0),
                    has_artwork: true,
                    ..set.clone()
                },
                Track {
                    id: FIRST.into(),
                    title: "One".into(),
                    artist: Some("Bjo\u{308}rk".into()),
                    album_artist: Some(" Björk ".into()),
                    album: Some("альбом е".into()),
                    genre: Some("electronic".into()),
                    track_number: Some(2),
                    disc_number: Some(1),
                    codec: "FLAC".into(),
                    sample_rate_hz: Some(44_100),
                    bit_depth: Some(16),
                    duration_secs: Some(20.0),
                    ..set.clone()
                },
                Track {
                    id: THIRD.into(),
                    title: "Three".into(),
                    artist: Some("Guest".into()),
                    album_artist: Some("Ensemble".into()),
                    genre: Some("Jazz".into()),
                    codec: "mp3".into(),
                    duration_secs: Some(25.0),
                    ..set
                },
            ];
            for track in &tracks {
                let path = music.join(&track.id);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, [1, 2, 3, 4]).unwrap();
            }
            let service = Service::with_stores(
                Box::new(TestCollection(Library {
                    folder: Some(music.clone()),
                    tracks,
                    ..Library::default()
                })),
                Box::new(TestAudio::default()),
                None,
                db.clone(),
                db,
            )
            .unwrap()
            .with_media_inspector(media.clone());
            Self {
                service,
                media,
                music,
                _profile: profile,
            }
        }

        fn call(&self, input: Value) -> Value {
            serde_json::to_value(self.try_call(input).unwrap()).unwrap()
        }

        fn try_call(&self, input: Value) -> Result<Reply, String> {
            self.service.execute(serde_json::from_value(input).unwrap())
        }

        fn played(&self, id: &str, session_id: &str, started_at: u64) {
            let library = self.service.library_snapshot().unwrap();
            let track = find_track(&library, id).unwrap();
            let key = indexed_source_key(&library, id).unwrap();
            self.service
                .history
                .checkpoint(session_id, &key, track, started_at, 1_000)
                .unwrap();
        }
    }

    #[test]
    fn playlists_resolve_reorder_and_retain_items_when_the_source_changes() {
        let app = CatalogFixture::new();
        assert!(app
            .try_call(json!({"op":"create_playlist","name":" "}))
            .is_err());
        let created =
            app.call(json!({"op":"create_playlist","name":" Sample ","description":"Example"}));
        let id = created["id"].as_str().unwrap();
        assert_eq!(created["name"], "Sample");
        let updated = app.call(json!({"op":"update_playlist","id":id,"name":"New name"}));
        assert_eq!(updated["name"], "New name");
        assert!(updated["description"].is_null());
        assert!(app
            .try_call(
                json!({"op":"add_to_playlist","playlist_id":id,"track_ids":[FIRST,"missing"]})
            )
            .is_err());

        let added = app.call(
            json!({"op":"add_to_playlist","playlist_id":id,"track_ids":[FIRST,SECOND,FIRST]}),
        );
        let items = added["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_ne!(items[0]["item_id"], items[2]["item_id"]);
        let moved = app.call(json!({"op":"reorder_playlist","playlist_id":id,"from":1,"to":0}));
        assert_eq!(moved["items"][0]["track_id"], SECOND);
        assert!(moved["items"][0]["available"].as_bool().unwrap());
        let removed = app.call(json!({
            "op":"remove_from_playlist","playlist_id":id,"item_id":items[2]["item_id"]
        }));
        assert_eq!(removed["items"].as_array().unwrap().len(), 2);

        let summaries = app.call(json!({"op":"list_playlists"}));
        assert_eq!(summaries[0]["track_count"], 2);
        assert_eq!(summaries[0]["total_duration_secs"], 52.0);
        let playing =
            app.call(json!({"op":"play_playlist","playlist_id":id,"start_track_id":FIRST}));
        assert_eq!(playing["track_id"], FIRST);
        assert_eq!(playing["context_name"], "New name");
        let queue = app.call(json!({"op":"get_queue"}));
        assert_eq!(queue["context"]["kind"], "playlist");
        assert_eq!(queue["context_tracks"], json!([SECOND, FIRST]));

        app.call(json!({"op":"set_folder","path":"other"}));
        let playlist = app.call(json!({"op":"get_playlist","id":id}));
        assert_eq!(playlist["items"][1]["track_id"], FIRST);
        assert_eq!(playlist["items"][1]["available"], false);
        assert_eq!(playlist["items"][1]["fallback_title"], "One");
        assert_eq!(playlist["items"][1]["fallback_artist"], "Bjo\u{308}rk");
        assert_eq!(
            app.call(json!({"op":"list_playlists"}))[0]["track_count"],
            0
        );
        assert!(app
            .try_call(json!({"op":"play_playlist","playlist_id":id}))
            .is_err());
        assert_eq!(app.call(json!({"op":"delete_playlist","id":id})), true);
        assert_eq!(app.call(json!({"op":"delete_playlist","id":id})), false);
    }

    #[test]
    fn m3u_round_trips_indexed_tracks_and_ignores_external_entries() {
        let app = CatalogFixture::new();
        let name = "Trips\r\n#EXTINF:0,Injected";
        let input = format!(
            "\u{feff}#EXTM3U\r\n{FIRST}\r\ntwo.flac\none\n#EXTINF:0,Guest - Three\nrenamed.mp3\n\
             #EXTINF:0,Björk - One\nhttps://example.test/one.flac\n/one.flac\nC:\\one.flac\n../one.flac\n\\\\server\\one.flac\nunknown.flac\n"
        );
        let report = app.call(json!({"op":"import_playlist_m3u","name":name,"content":input}));
        assert_eq!(report["matched"], 4);
        assert_eq!(report["unmatched"], 6);
        let playlist_id = &report["playlist_id"];
        let export = app.call(json!({"op":"export_playlist_m3u","playlist_id":playlist_id}));
        assert_eq!(export["track_count"], 4);
        assert!(!export["filename"]
            .as_str()
            .unwrap()
            .contains(['\r', '\n', ':']));
        let content = export["content"].as_str().unwrap();
        assert_eq!(content.lines().count(), 9);
        assert!(content.starts_with("#EXTM3U\n"));
        assert!(!content.contains('\r'));
        assert!(content.contains("Трёх  строчный"));
        let round_trip =
            app.call(json!({"op":"import_playlist_m3u","name":"Round trip","content":content}));
        assert_eq!(round_trip["matched"], 4);
        assert_eq!(round_trip["unmatched"], 0);
        assert!(app.try_call(json!({
            "op":"import_playlist_m3u","name":"Huge","content":"é".repeat(MAX_M3U_BYTES / 2 + 1),
        })).is_err());
        assert_eq!(
            app.call(json!({"op":"list_playlists"}))
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn m3u_export_keeps_comment_like_filenames_as_track_entries() {
        let stored = StoredPlaylist {
            id: "id".into(),
            name: "list".into(),
            description: None,
            created_at: 0,
            updated_at: 0,
            items: vec![StoredPlaylistItem {
                item_id: "item".into(),
                source_key: "source".into(),
                track_id: "#1\r\nSong.flac".into(),
                added_at: 0,
                fallback_title: "Title\r\n#EXTM3U".into(),
                fallback_artist: None,
                fallback_album: None,
            }],
        };
        let export = export_m3u(&resolve_playlist(
            stored,
            &SourceIndex::new(&Library::default()),
        ));
        assert_eq!(export.track_count, 1);
        assert_eq!(
            export.content,
            "#EXTM3U\n#EXTINF:-1,Title  #EXTM3U\n./#1  Song.flac\n"
        );
    }

    #[test]
    fn favorites_smart_playlists_and_statistics_use_indexed_source_keys() {
        let app = CatalogFixture::new();
        app.call(json!({"op":"play","id":FIRST}));
        assert_eq!(
            app.call(json!({"op":"set_favorite","track_id":FIRST,"favorite":true})),
            true
        );
        assert_eq!(
            app.call(json!({"op":"toggle_favorite","track_id":SECOND})),
            true
        );
        let favorites = app.call(json!({"op":"get_favorites"}));
        assert_eq!(favorites[0]["id"], SECOND);
        assert_eq!(favorites[1]["id"], FIRST);
        assert_eq!(app.call(json!({"op":"state"}))["is_favorite"], true);
        assert_eq!(
            app.call(json!({"op":"get_smart_playlist","kind":"favorites"})),
            favorites
        );
        assert_eq!(
            app.call(json!({"op":"get_smart_playlist","kind":"hi_res_lossless"}))[0]["id"],
            SECOND
        );

        app.played(FIRST, "first", 100);
        app.played(FIRST, "second", 200);
        app.played(SECOND, "third", 300);
        assert_eq!(
            app.call(json!({"op":"get_smart_playlist","kind":"most_played"}))[0]["id"],
            FIRST
        );
        assert_eq!(
            app.call(json!({"op":"get_smart_playlist","kind":"recently_played"}))[0]["id"],
            SECOND
        );
        assert_eq!(
            app.call(json!({"op":"get_smart_playlist","kind":"unplayed"}))[0]["id"],
            THIRD
        );
        let stats = app.call(json!({"op":"listening_stats","limit":1}));
        assert_eq!(stats["total_sessions"], 3);
        assert_eq!(stats["total_ms"], 3_000);
        assert_eq!(stats["top_tracks"][0]["track_id"], FIRST);
        let history = app.call(json!({"op":"listening_history","query":"трех"}));
        assert_eq!(history["total_sessions"], 1);
        assert_eq!(history["entries"][0]["track"]["id"], SECOND);
        let ordered = app.call(json!({"op":"library_query","sort_by":"most_played"}));
        assert_eq!(ordered["tracks"][0]["id"], FIRST);

        app.call(json!({"op":"set_folder","path":"other"}));
        assert_eq!(app.call(json!({"op":"get_favorites"})), json!([]));
        assert_eq!(
            app.call(json!({"op":"get_smart_playlist","kind":"unplayed"}))
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn artist_membership_is_shared_by_listing_query_and_playback() {
        let app = CatalogFixture::new();
        let artists = app.call(json!({"op":"list_artists"}));
        for name in ["Guest", "Ensemble"] {
            let group = artists
                .as_array()
                .unwrap()
                .iter()
                .find(|group| group["name"] == name)
                .unwrap();
            assert_eq!(group["track_count"], 1);
            let query = app.call(json!({"op":"library_query","artist":name}));
            assert_eq!(query["total"], 1);
            assert_eq!(query["tracks"][0]["id"], THIRD);
        }
        let playing = app.call(json!({"op":"play_context","kind":"artist","id":" Ensemble "}));
        assert_eq!(playing["track_id"], THIRD);
        assert_eq!(playing["context_name"], "Ensemble");
        assert_eq!(
            app.call(json!({"op":"get_queue"}))["context_tracks"],
            json!([THIRD])
        );
    }

    #[test]
    fn browse_and_query_use_shared_normalization_and_album_disc_order() {
        let app = CatalogFixture::new();
        let albums = app.call(json!({"op":"list_albums"}));
        let album = albums
            .as_array()
            .unwrap()
            .iter()
            .find(|album| album["track_count"] == 2)
            .unwrap();
        assert_eq!(album["cover_track_id"], SECOND);
        assert_eq!(album["total_duration_secs"], 52.0);
        let artists = app.call(json!({"op":"list_artists"}));
        assert_eq!(artists[0]["track_count"], 2);
        assert_eq!(artists[0]["album_count"], 1);
        let genres = app.call(json!({"op":"list_genres"}));
        assert_eq!(genres[0]["track_count"], 2);
        let playing = app.call(json!({"op":"play_context","kind":"album","id":album["key"]}));
        assert_eq!(playing["track_id"], FIRST);
        assert_eq!(app.call(json!({"op":"next"}))["track_id"], SECOND);

        let page = app.call(json!({
            "op":"library_query","query":"ТРЕХ","artist":"Bjo\u{308}rk","album":"АЛЬБОМ Е",
            "genre":"electronic","codec":"flac","lossless_only":true,"hi_res_only":true,
        }));
        assert_eq!(page["limit"], 50);
        assert_eq!(page["total"], 1);
        assert_eq!(page["tracks"][0]["id"], SECOND);
        let page = app.call(json!({"op":"library_query","sort_by":"duration","sort_dir":"desc","limit":1,"offset":1}));
        assert_eq!(page["total"], 3);
        assert_eq!(page["next_offset"], 2);
        assert_eq!(page["tracks"][0]["id"], THIRD);
        let page = app.call(json!({"op":"library_query","limit":600,"favorites_only":true}));
        assert_eq!(page["limit"], 200);
        assert_eq!(page["total"], 0);
    }

    #[test]
    fn bookmarks_are_validated_and_resolved_only_against_the_active_source() {
        let app = CatalogFixture::new();
        assert!(app.try_call(json!({"op":"add_bookmark","track_id":FIRST,"position_secs":22,"label":"Outside track"})).is_err());
        let bookmark = app.call(
            json!({"op":"add_bookmark","track_id":FIRST,"position_secs":12.5,"label":" Chorus "}),
        );
        assert_eq!(bookmark["label"], "Chorus");
        assert_eq!(bookmark["position_secs"], 12.5);
        assert_eq!(
            app.call(json!({"op":"list_bookmarks","track_id":FIRST})),
            json!([bookmark])
        );
        assert_eq!(
            app.call(json!({"op":"list_bookmarks","track_id":SECOND})),
            json!([])
        );
        app.call(json!({"op":"set_folder","path":"other"}));
        assert_eq!(app.call(json!({"op":"list_bookmarks"})), json!([]));
        app.call(json!({"op":"set_folder","path":app.music}));
        assert_eq!(app.call(json!({"op":"list_bookmarks"})), json!([bookmark]));
        assert_eq!(
            app.call(json!({"op":"delete_bookmark","id":bookmark["id"]})),
            true
        );
        assert_eq!(
            app.call(json!({"op":"delete_bookmark","id":bookmark["id"]})),
            false
        );
    }

    #[test]
    fn media_commands_validate_paths_and_cache_artwork_by_source_fingerprint() {
        let app = CatalogFixture::new();
        assert_eq!(
            app.service.resolve_track_path(FIRST).unwrap(),
            app.music.join(FIRST)
        );
        assert!(app.service.resolve_track_path("../outside.flac").is_err());
        let metadata = app.call(json!({"op":"get_track_artwork","id":FIRST,"include_data":false}));
        assert_eq!(metadata["mime_type"], "image/png");
        assert_eq!(metadata["byte_len"], 4);
        assert!(metadata.get("data_base64").is_none());
        let encoded = app.call(json!({"op":"get_track_artwork","id":FIRST}));
        assert_eq!(encoded["data_base64"], "AQIDBA==");
        assert_eq!(app.media.0.load(Ordering::Relaxed), 1);
        assert_eq!(
            app.call(json!({"op":"get_track_lyrics","id":FIRST}))["track_id"],
            FIRST
        );
        assert_eq!(app.call(json!({"op":"get_storage_info"}))["track_count"], 3);
        {
            let mut session = lock(&app.service.session).unwrap();
            let track = Arc::make_mut(&mut session.library)
                .tracks
                .iter_mut()
                .find(|track| track.id == FIRST)
                .unwrap();
            track.file_size_bytes = Some(1234);
        }
        app.call(json!({"op":"get_track_artwork","id":FIRST}));
        assert_eq!(app.media.0.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn artwork_cache_invalidates_for_an_equal_size_file_with_new_mtime() {
        let app = CatalogFixture::new();
        let artwork = || app.call(json!({"op":"get_track_artwork","id":FIRST}));
        assert_eq!(artwork()["data_base64"], "AQIDBA==");
        let path = app.music.join(FIRST);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, [5, 6, 7, 8]).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified + std::time::Duration::from_secs(2))
            .unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), 4);
        assert_eq!(artwork()["data_base64"], "BQYHCA==");
        assert_eq!(artwork()["data_base64"], "BQYHCA==");
        assert_eq!(app.media.0.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn library_search_matches_codec_and_album_artist_metadata() {
        let app = CatalogFixture::new();
        let mut session = lock(&app.service.session).unwrap();
        let tracks = &mut Arc::make_mut(&mut session.library).tracks;
        tracks[0].id = "audio-with-no-extension".into();
        tracks[0].title = "Midnight Drift".into();
        tracks[0].album_artist = Some("Drift Ensemble".into());
        drop(session);
        let result = app.call(json!({"op":"library_query","query":"drift flac"}));
        assert_eq!(result["total"], 1);
        assert_eq!(result["tracks"][0]["id"], "audio-with-no-extension");
        let result = app.call(json!({"op":"library_query","artist":"DRIFT ENSEMBLE"}));
        assert_eq!(result["total"], 1);
        assert_eq!(result["tracks"][0]["id"], "audio-with-no-extension");
    }

    #[test]
    fn playlist_can_start_on_the_second_occurrence_and_keeps_the_full_context() {
        let app = CatalogFixture::new();
        let playlist = app.call(json!({"op":"create_playlist","name":"Repeats"}));
        let id = &playlist["id"];
        let playlist = app.call(json!({
            "op":"add_to_playlist","playlist_id":id,"track_ids":[FIRST,SECOND,FIRST,THIRD]
        }));
        let start_item_id = &playlist["items"][2]["item_id"];
        let play = || {
            app.call(json!({"op":"play_playlist","playlist_id":id,"start_item_id":start_item_id}))
        };
        assert_eq!(play()["track_id"], FIRST);
        let queue = app.call(json!({"op":"get_queue"}));
        assert_eq!(
            queue["context_tracks"],
            json!([FIRST, SECOND, FIRST, THIRD])
        );
        assert_eq!(queue["current_index"], 2);
        assert_eq!(app.call(json!({"op":"previous"}))["track_id"], SECOND);
        play();
        assert_eq!(app.call(json!({"op":"next"}))["track_id"], THIRD);
        app.call(json!({"op":"set_repeat_mode","mode":"all"}));
        for track in [FIRST, SECOND, FIRST, THIRD] {
            assert_eq!(app.call(json!({"op":"next"}))["track_id"], track);
        }
        play();
        app.call(json!({"op":"set_shuffle","enabled":true}));
        app.call(json!({"op":"set_shuffle","enabled":false}));
        assert_eq!(app.call(json!({"op":"get_queue"}))["current_index"], 2);
    }

    #[test]
    fn play_library_query_keeps_sorted_favorites_across_the_default_page_boundary() {
        let app = CatalogFixture::new();
        {
            let mut session = lock(&app.service.session).unwrap();
            Arc::make_mut(&mut session.library).tracks = (0..124)
                .map(|i| Track {
                    id: format!("track-{i:03}"),
                    title: format!("Track {i:03}"),
                    ..Track::default()
                })
                .collect();
        }
        for i in (0..124).step_by(2) {
            app.call(
                json!({"op":"set_favorite","track_id":format!("track-{i:03}"),"favorite":true}),
            );
        }
        let playing = app.call(json!({
            "op":"play_library_query","favorites_only":true,"sort_by":"title","sort_dir":"desc",
            "name":"My favorites","start_track_id":"track-024"
        }));
        assert_eq!(playing["context_name"], "My favorites");
        assert_eq!(playing["track_id"], "track-024");
        let queue = app.call(json!({"op":"get_queue"}));
        assert_eq!(queue["context_tracks"].as_array().unwrap().len(), 62);
        assert_eq!(queue["context_tracks"][0], "track-122");
        assert_eq!(queue["current_index"], 49);
        assert_eq!(app.call(json!({"op":"next"}))["track_id"], "track-022");
        assert_eq!(app.call(json!({"op":"next"}))["track_id"], "track-020");
    }

    #[test]
    fn history_and_top_tracks_resolve_only_the_active_source_for_identical_filenames() {
        let app = CatalogFixture::new();
        let play_first_in = |folder: &Path, session_id, at| {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("01.flac"), b"cached audio").unwrap();
            app.call(json!({"op":"set_folder","path":folder}));
            let mut session = lock(&app.service.session).unwrap();
            Arc::make_mut(&mut session.library).tracks[0].id = "01.flac".into();
            drop(session);
            app.played("01.flac", session_id, at);
        };
        let second = app.music.with_file_name("other");
        play_first_in(&app.music, "old", 100);
        play_first_in(&second, "current", 200);
        let history = app.call(json!({"op":"listening_history"}));
        assert_eq!(history["entries"][0]["available_track_id"], "01.flac");
        assert!(history["entries"][1].get("available_track_id").is_none());
        let stats = app.call(json!({"op":"listening_stats"}));
        let top = stats["top_tracks"].as_array().unwrap();
        assert_eq!(top.len(), 2);
        assert_eq!(
            top.iter()
                .filter(|track| track["available_track_id"] == "01.flac")
                .count(),
            1
        );
        assert!(top
            .iter()
            .any(|track| track.get("available_track_id").is_none()));
    }
}
