# Working on FEOMS

- Keep the interface simple. Identify the listener task a new feature supports.
- Make the track list the main listening view on every platform. Reserve full-screen listening views for track lists and queues. Show the current track, artwork, and playback controls in the player dock or in a panel that keeps the list visible.
- Read the library and play music from the device's local cache. The user's Google Drive is the main collection store. FEOMS uses a dedicated read/write folder for original uploads and reconciles changes with the local cache in the background. Verify that a saved track can be found and played with networking disabled.
- Give the user's AI agent the same access to actions and state as the user interface, through MCP or another programmatic interface. Verify the same scenario through both interfaces. After an agent pauses a track, the player must show it as paused. When playback resumes in the UI, the agent must see that it resumed.
- When the user asks to use their browser, use Helium through the ChatGPT extension.
- Use Tauri and Rust. The presentation layer calls application use cases, which use domain types and ports. Filesystem, audio analysis, and playback adapters belong in infrastructure. Wire the adapters at the application entry point.
- Show the original audio stream's properties and clearly label bitrate estimates. For playback changes, test at least one MP3 and one high-sample-rate lossless file.
- Prefer code-level tests, fixtures, and other automated checks. Use simulators or emulators when platform behavior needs additional coverage. Reserve physical-device testing for explicit requests or hardware-specific behavior that automated checks cannot verify.
- During interactive desktop work, keep FEOMS running with `npm run dev` so frontend edits reload the window and Rust edits rebuild and restart the app. After an app change, verify that the running session picked it up.
- Use the official Google Drive API v3 as the primary source. Download originals to persistent private application storage. Keep the previous offline collection available until the new snapshot is successfully published.
- Consider Android and iOS when changing sync, authorization, or playback. Use built-in decoders on mobile. Test a cold start with downloaded music separately from Google consent.
