use crate::domain::{AudioSettings, Bookmark, ResumeState};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Mutex};

pub(crate) const ARTWORK_CACHE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPlaylistSummary {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub track_count: usize,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPlaylist {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    pub items: Vec<StoredPlaylistItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPlaylistItem {
    pub item_id: String,
    pub source_key: String,
    pub track_id: String,
    pub added_at: u64,
    pub fallback_title: String,
    pub fallback_artist: Option<String>,
    pub fallback_album: Option<String>,
}

pub struct ItemMove {
    pub from: Option<usize>,
    pub to: Option<usize>,
    pub item_id: Option<String>,
    pub delta: Option<i32>,
}

impl ItemMove {
    pub(crate) fn indices(
        &self,
        len: usize,
        find_item: impl FnOnce(&str) -> Result<Option<usize>, String>,
        missing: &str,
        invalid: &str,
    ) -> Result<(usize, usize), String> {
        let from = match self.item_id.as_deref() {
            Some(id) => find_item(id)?.ok_or(missing)?,
            None => self.from.ok_or(invalid)?,
        };
        let to = self
            .to
            .or_else(|| from.checked_add_signed(self.delta? as isize))
            .ok_or(invalid)?;
        if from >= len || to >= len {
            return Err(invalid.into());
        }
        Ok((from, to))
    }
}

pub trait UserDataStore: Send + Sync {
    fn get_meta(&self, key: &str) -> Result<Option<String>, String>;
    fn set_meta(&self, key: &str, value: &str) -> Result<(), String>;
    fn load_audio_settings(&self) -> Result<AudioSettings, String>;
    fn save_audio_settings(&self, settings: &AudioSettings) -> Result<(), String>;
    fn load_resume_state(&self) -> Result<Option<ResumeState>, String>;
    fn save_resume_state(&self, state: Option<&ResumeState>) -> Result<(), String>;

    fn list_favorites(&self) -> Result<Vec<(String, u64)>, String>;
    fn set_favorite(&self, source_key: &str, favorite: bool, added_at: u64)
        -> Result<bool, String>;
    fn is_favorite(&self, source_key: &str) -> Result<bool, String>;

    fn list_playlists(&self) -> Result<Vec<StoredPlaylistSummary>, String>;
    fn get_playlist(&self, id: &str) -> Result<Option<StoredPlaylist>, String>;
    fn create_playlist(
        &self,
        id: &str,
        name: &str,
        description: Option<&str>,
        now: u64,
    ) -> Result<StoredPlaylist, String>;
    fn update_playlist(
        &self,
        id: &str,
        name: &str,
        description: Option<&str>,
        now: u64,
    ) -> Result<StoredPlaylist, String>;
    fn delete_playlist(&self, id: &str) -> Result<bool, String>;
    fn add_playlist_items(
        &self,
        playlist_id: &str,
        items: &[StoredPlaylistItem],
        now: u64,
    ) -> Result<StoredPlaylist, String>;
    fn remove_playlist_item(
        &self,
        playlist_id: &str,
        item_id: &str,
        now: u64,
    ) -> Result<StoredPlaylist, String>;
    fn reorder_playlist_item(
        &self,
        playlist_id: &str,
        movement: ItemMove,
        now: u64,
    ) -> Result<StoredPlaylist, String>;

    fn list_bookmarks(&self, source_key: Option<&str>) -> Result<Vec<Bookmark>, String>;
    fn add_bookmark(&self, bookmark: &Bookmark) -> Result<(), String>;
    fn delete_bookmark(&self, id: &str) -> Result<bool, String>;

    fn get_cached_artwork(
        &self,
        cache_key: &str,
        now: u64,
    ) -> Result<Option<(String, Vec<u8>)>, String>;
    fn put_cached_artwork(
        &self,
        cache_key: &str,
        mime_type: &str,
        data: &[u8],
        now: u64,
    ) -> Result<(), String>;
}

#[derive(Default)]
pub struct InMemoryUserDataStore(Mutex<Memory>);

#[derive(Default)]
struct Memory {
    audio: AudioSettings,
    meta: HashMap<String, String>,
    resume: Option<ResumeState>,
    favorites: HashMap<String, u64>,
    playlists: HashMap<String, StoredPlaylist>,
    bookmarks: HashMap<String, Bookmark>,
    artwork: Vec<CachedArtwork>,
}

struct CachedArtwork {
    key: String,
    mime_type: String,
    data: Vec<u8>,
    accessed_at: u64,
}

pub(crate) fn validate_position(position_secs: f64) -> Result<(), String> {
    if position_secs.is_finite() && position_secs >= 0.0 {
        Ok(())
    } else {
        Err("Недопустимая позиция воспроизведения.".into())
    }
}

pub(crate) const UNKNOWN_PLAYLIST: &str = "Плейлист не найден.";
pub(crate) const UNKNOWN_PLAYLIST_ITEM: &str = "Трек плейлиста не найден.";
pub(crate) const INVALID_PLAYLIST_POSITION: &str = "Позиция трека за пределами плейлиста.";

impl InMemoryUserDataStore {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Memory>, String> {
        self.0.lock().map_err(|error| error.to_string())
    }

    fn edit_playlist(
        &self,
        id: &str,
        now: u64,
        edit: impl FnOnce(&mut StoredPlaylist) -> Result<(), String>,
    ) -> Result<StoredPlaylist, String> {
        let mut memory = self.lock()?;
        let playlist = memory.playlists.get_mut(id).ok_or(UNKNOWN_PLAYLIST)?;
        edit(playlist)?;
        playlist.updated_at = now;
        Ok(playlist.clone())
    }
}

impl UserDataStore for InMemoryUserDataStore {
    fn get_meta(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.lock()?.meta.get(key).cloned())
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<(), String> {
        self.lock()?.meta.insert(key.into(), value.into());
        Ok(())
    }

    fn load_audio_settings(&self) -> Result<AudioSettings, String> {
        Ok(self.lock()?.audio.clone())
    }

    fn save_audio_settings(&self, settings: &AudioSettings) -> Result<(), String> {
        self.lock()?.audio = settings.sanitized();
        Ok(())
    }

    fn load_resume_state(&self) -> Result<Option<ResumeState>, String> {
        Ok(self.lock()?.resume.clone())
    }

    fn save_resume_state(&self, state: Option<&ResumeState>) -> Result<(), String> {
        if let Some(state) = state {
            validate_position(state.position_secs)?;
        }
        self.lock()?.resume = state.cloned();
        Ok(())
    }

    fn list_favorites(&self) -> Result<Vec<(String, u64)>, String> {
        let mut favorites: Vec<_> = self.lock()?.favorites.clone().into_iter().collect();
        favorites.sort_by(|(key_a, a), (key_b, b)| b.cmp(a).then_with(|| key_a.cmp(key_b)));
        Ok(favorites)
    }

    fn set_favorite(
        &self,
        source_key: &str,
        favorite: bool,
        added_at: u64,
    ) -> Result<bool, String> {
        let mut memory = self.lock()?;
        if favorite {
            memory
                .favorites
                .entry(source_key.into())
                .or_insert(added_at);
        } else {
            memory.favorites.remove(source_key);
        }
        Ok(favorite)
    }

    fn is_favorite(&self, source_key: &str) -> Result<bool, String> {
        Ok(self.lock()?.favorites.contains_key(source_key))
    }

    fn list_playlists(&self) -> Result<Vec<StoredPlaylistSummary>, String> {
        let mut summaries: Vec<_> = self
            .lock()?
            .playlists
            .values()
            .map(|playlist| StoredPlaylistSummary {
                id: playlist.id.clone(),
                name: playlist.name.clone(),
                description: playlist.description.clone(),
                track_count: playlist.items.len(),
                created_at: playlist.created_at,
                updated_at: playlist.updated_at,
            })
            .collect();
        summaries.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(summaries)
    }

    fn get_playlist(&self, id: &str) -> Result<Option<StoredPlaylist>, String> {
        Ok(self.lock()?.playlists.get(id).cloned())
    }

    fn create_playlist(
        &self,
        id: &str,
        name: &str,
        description: Option<&str>,
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        let mut memory = self.lock()?;
        if memory.playlists.contains_key(id) {
            return Err("Плейлист уже существует.".into());
        }
        let playlist = StoredPlaylist {
            id: id.into(),
            name: name.into(),
            description: description.map(str::to_owned),
            created_at: now,
            updated_at: now,
            items: Vec::new(),
        };
        memory.playlists.insert(id.into(), playlist.clone());
        Ok(playlist)
    }

    fn update_playlist(
        &self,
        id: &str,
        name: &str,
        description: Option<&str>,
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        self.edit_playlist(id, now, |playlist| {
            playlist.name = name.into();
            playlist.description = description.map(str::to_owned);
            Ok(())
        })
    }

    fn delete_playlist(&self, id: &str) -> Result<bool, String> {
        Ok(self.lock()?.playlists.remove(id).is_some())
    }

    fn add_playlist_items(
        &self,
        playlist_id: &str,
        items: &[StoredPlaylistItem],
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        let mut memory = self.lock()?;
        if !memory.playlists.contains_key(playlist_id) {
            return Err(UNKNOWN_PLAYLIST.into());
        }
        let mut ids: std::collections::HashSet<_> = memory
            .playlists
            .values()
            .flat_map(|playlist| &playlist.items)
            .map(|item| item.item_id.as_str())
            .collect();
        if items.iter().any(|item| !ids.insert(&item.item_id)) {
            return Err("Идентификатор трека плейлиста уже существует.".into());
        }
        let playlist = memory
            .playlists
            .get_mut(playlist_id)
            .ok_or(UNKNOWN_PLAYLIST)?;
        playlist.items.extend_from_slice(items);
        playlist.updated_at = now;
        Ok(playlist.clone())
    }

    fn remove_playlist_item(
        &self,
        playlist_id: &str,
        item_id: &str,
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        self.edit_playlist(playlist_id, now, |playlist| {
            let index = playlist
                .items
                .iter()
                .position(|item| item.item_id == item_id)
                .ok_or(UNKNOWN_PLAYLIST_ITEM)?;
            playlist.items.remove(index);
            Ok(())
        })
    }

    fn reorder_playlist_item(
        &self,
        playlist_id: &str,
        movement: ItemMove,
        now: u64,
    ) -> Result<StoredPlaylist, String> {
        self.edit_playlist(playlist_id, now, |playlist| {
            let (from, to) = movement.indices(
                playlist.items.len(),
                |id| Ok(playlist.items.iter().position(|item| item.item_id == id)),
                UNKNOWN_PLAYLIST_ITEM,
                INVALID_PLAYLIST_POSITION,
            )?;
            let item = playlist.items.remove(from);
            playlist.items.insert(to, item);
            Ok(())
        })
    }

    fn list_bookmarks(&self, source_key: Option<&str>) -> Result<Vec<Bookmark>, String> {
        let mut bookmarks: Vec<_> = self
            .lock()?
            .bookmarks
            .values()
            .filter(|bookmark| source_key.is_none_or(|key| key == bookmark.source_key))
            .cloned()
            .collect();
        bookmarks.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(bookmarks)
    }

    fn add_bookmark(&self, bookmark: &Bookmark) -> Result<(), String> {
        validate_position(bookmark.position_secs)?;
        let mut memory = self.lock()?;
        if memory.bookmarks.contains_key(&bookmark.id) {
            return Err("Закладка уже существует.".into());
        }
        memory
            .bookmarks
            .insert(bookmark.id.clone(), bookmark.clone());
        Ok(())
    }

    fn delete_bookmark(&self, id: &str) -> Result<bool, String> {
        Ok(self.lock()?.bookmarks.remove(id).is_some())
    }

    fn get_cached_artwork(
        &self,
        cache_key: &str,
        now: u64,
    ) -> Result<Option<(String, Vec<u8>)>, String> {
        let mut memory = self.lock()?;
        let Some(index) = memory.artwork.iter().position(|art| art.key == cache_key) else {
            return Ok(None);
        };
        let mut art = memory.artwork.remove(index);
        art.accessed_at = now;
        let result = (art.mime_type.clone(), art.data.clone());
        memory.artwork.push(art);
        Ok(Some(result))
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
        let mut memory = self.lock()?;
        memory.artwork.retain(|art| art.key != cache_key);
        memory.artwork.push(CachedArtwork {
            key: cache_key.into(),
            mime_type: mime_type.into(),
            data: data.to_vec(),
            accessed_at: now,
        });
        // Stable sorting retains access order when timestamps are equal.
        memory.artwork.sort_by_key(|art| art.accessed_at);
        let mut total = 0;
        let keep_from = memory
            .artwork
            .iter()
            .rposition(|art| {
                total += art.data.len();
                total > ARTWORK_CACHE_BYTES
            })
            .map_or(0, |index| index + 1);
        memory.artwork.drain(..keep_from);
        Ok(())
    }
}
