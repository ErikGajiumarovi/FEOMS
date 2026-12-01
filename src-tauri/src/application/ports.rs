use crate::domain::{Library, Playback};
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
