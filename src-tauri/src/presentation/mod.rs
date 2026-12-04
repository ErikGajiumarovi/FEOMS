pub mod agent;
pub(crate) mod agent_setup;
pub mod desktop;
mod discovery;
#[cfg(target_os = "macos")]
pub(crate) mod macos_media;
mod mcp;
