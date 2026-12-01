# Contributing to FEOMS

Fork the repository, make your change on a branch, and open a pull request against `main`. Describe the listener or maintenance task it supports. Use [AGENTS.md](AGENTS.md) for project conventions and keep OAuth credentials, agent tokens, and private media out of commits and reports.

## Development checks

Install the [desktop prerequisites](README.md#desktop-setup), use stable Rust with rustfmt and Clippy, and run these commands from the repository root.

```sh
cargo fmt --manifest-path src-tauri/Cargo.toml --all --check
cargo clippy --locked --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --locked --manifest-path src-tauri/Cargo.toml --all-targets
node --check ui/app.js
```

CI runs these checks on macOS, Linux, and Windows. The live playback smoke test also needs FFmpeg, ffprobe, libmpv, and audio output. On a machine with those dependencies, run it with `cargo test --locked --manifest-path src-tauri/Cargo.toml plays_downloaded_mp3_and_high_rate_flac_after_offline_restart -- --ignored`. For changes to playback or sync, also exercise the UI and MCP with cached tracks in offline mode.

## Releases

Run the **Release** workflow manually to test packaging and download the resulting artifacts. The workflow builds a macOS arm64 application archive, an Ubuntu 24.04 x64 Debian package, and a portable Windows x64 archive. See the [mobile build instructions](README.md#mobile-builds) for Android and iOS.

Set the release version in the app and package manifests, merge the changes to `main`, and wait for its CI run to pass. Create and push the matching version tag, such as `v0.2.0`. The workflow checks the tag against the Tauri manifest and the successful CI run on `main`, builds the desktop packages, and creates a draft GitHub release with SHA-256 checksums. Review the packages and notes before publishing the draft.
