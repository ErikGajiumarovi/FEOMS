#[cfg(desktop)]
pub mod audio;
#[cfg(mobile)]
#[path = "mobile_audio.rs"]
pub mod audio;
pub mod collection;
pub mod database;
#[cfg(desktop)]
pub mod desktop_auth;
pub mod drive;
pub mod local_files;
pub mod media;
#[cfg(mobile)]
pub mod mobile_auth;
#[cfg(desktop)]
mod probe;
#[cfg(mobile)]
#[path = "mobile_probe.rs"]
mod probe;
