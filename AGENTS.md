# Working on FEOMS

- Keep the interface simple. Identify the listener task a new feature supports.
- Read the library and play music from the device's local cache. The user's Google Drive is the main collection store. FEOMS uses a dedicated read/write folder for original uploads and reconciles changes with the local cache in the background. Verify that a saved track can be found and played with networking disabled.
- Give the user's AI agent the same access to actions and state as the user interface, through MCP or another programmatic interface. Verify the same scenario through both interfaces. After an agent pauses a track, the player must show it as paused. When playback resumes in the UI, the agent must see that it resumed.
- Use `$bmw` where an independent review of the plan or result is appropriate.
- When the user asks to use their browser, use Helium through the ChatGPT extension.
- Use Tauri and Rust. The presentation layer calls application use cases, which use domain types and ports. Filesystem, audio analysis, and playback adapters belong in infrastructure. Wire the adapters at the application entry point.
- Show the original audio stream's properties and clearly label bitrate estimates. For playback changes, test at least one MP3 and one high-sample-rate lossless file.
- Use the official Google Drive API v3 as the primary source. Download originals to persistent private application storage. Keep the previous offline collection available until the new snapshot is successfully published. A local folder is an additional source on desktop.
- Consider Android and iOS when changing sync, authorization, or playback. Use built-in decoders on mobile. Test a cold start with downloaded music separately from Google consent.
