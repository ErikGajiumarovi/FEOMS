use crate::domain::{EqualizerSettings, Library, Playback, StorageInfo, TrackLyrics};
use std::path::{Path, PathBuf};

pub trait Audio: Send {
    fn play(&mut self, id: &str, path: &Path) -> Result<(), String>;
    fn pause(&mut self) -> Result<(), String>;
    fn resume(&mut self) -> Result<(), String>;
    fn stop(&mut self) -> Result<(), String>;
    /// After a successful seek, state reports the settled source position.
    fn seek(&mut self, _seconds: f64) -> Result<(), String> {
        Err("Перемотка не поддерживается.".into())
    }
    fn set_volume(&mut self, _volume: f64) -> Result<(), String> {
        Ok(())
    }
    fn set_muted(&mut self, _muted: bool) -> Result<(), String> {
        Ok(())
    }
    fn set_speed(&mut self, _speed: f64) -> Result<(), String> {
        Ok(())
    }
    fn set_audio_dsp(&mut self, _gain_db: f64, _eq: &EqualizerSettings) -> Result<(), String> {
        Ok(())
    }
    fn state(&mut self) -> Playback;
    /// Consume a natural end even if state has already reported Stopped.
    fn take_finished(&mut self) -> Option<(String, f64)> {
        None
    }
}

pub trait Collection: Send + Sync {
    fn load(&self) -> Result<Library, String>;
    fn scan(&self, folder: &Path) -> Result<Library, String>;
    fn save(&self, library: &Library) -> Result<(), String>;
    fn resolve(&self, folder: &Path, id: &str) -> Result<PathBuf, String>;
}

pub trait MediaInspector: Send + Sync {
    fn extract_artwork(&self, path: &Path) -> Result<Option<(String, Vec<u8>)>, String>;
    fn extract_lyrics(
        &self,
        path: &Path,
        library_root: &Path,
        is_drive: bool,
    ) -> Result<Option<TrackLyrics>, String>;
    fn storage_info(&self, library: &Library) -> Result<StorageInfo, String>;
}

#[derive(Default)]
pub struct NoMediaInspector;

impl MediaInspector for NoMediaInspector {
    fn extract_artwork(&self, _path: &Path) -> Result<Option<(String, Vec<u8>)>, String> {
        Ok(None)
    }

    fn extract_lyrics(
        &self,
        _path: &Path,
        _library_root: &Path,
        _is_drive: bool,
    ) -> Result<Option<TrackLyrics>, String> {
        Ok(None)
    }

    fn storage_info(&self, _library: &Library) -> Result<StorageInfo, String> {
        Ok(StorageInfo::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_inspector_stub_returns_absent_media_and_empty_storage() {
        let inspector: &dyn MediaInspector = &NoMediaInspector;
        let path = Path::new("song.flac");
        assert_eq!(inspector.extract_artwork(path).unwrap(), None);
        assert_eq!(
            inspector
                .extract_lyrics(path, Path::new("."), true)
                .unwrap(),
            None
        );
        assert_eq!(
            inspector.storage_info(&Library::default()).unwrap(),
            StorageInfo::default()
        );
    }
}
