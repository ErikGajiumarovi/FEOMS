pub mod agent;
pub mod desktop;
mod discovery;
#[cfg(target_os = "macos")]
pub(crate) mod macos_media;
mod mcp;
