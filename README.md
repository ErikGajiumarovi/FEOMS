# FEOMS — Fuck Every Other Music Service

FEOMS is a local-first music player for desktop, Android, and iOS. It syncs original audio files from Google Drive and plays from a private on-device cache. You and your AI agent can control the same player and browse the same library.

## Desktop setup

1. Install Rust, Node.js, npm, and the [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/) for your platform.
2. Install **libmpv** and **ffprobe**. On macOS, run `brew install mpv ffmpeg`. On Debian or Ubuntu, install `libmpv2` and `ffmpeg`. On Windows 10 (1803 or later) or Windows 11, add `ffprobe.exe` and `libmpv-2.dll` (or `mpv-2.dll`) and its dependencies to `PATH`. Match the library's architecture to FEOMS. Run `ffprobe -protocols` to confirm the build supports the `fd` or `handle` input protocol.
3. From the repository root, run `npm ci` and `npm run dev`. Use `npm run build` to build the desktop application or `npm run build -- --bundles app` for just the macOS app bundle. Playback and indexing still require the audio dependencies at runtime.

On desktop, you can also select a local folder and refresh its index from the source settings.

## Google Drive library

Connect your account in FEOMS. The app creates or reuses a dedicated **FEOMS** folder at the root of Google Drive and starts downloading its contents. You can also select another Drive folder for reading. To upload originals, use **Add tracks** on desktop or the `drive_upload` command. On a phone, add tracks to the FEOMS folder using Google Drive. The player checks for changes at startup, after connecting, when connectivity returns, and once per minute while it is running. If you select a desktop local folder, it stays active while FEOMS updates its dedicated Drive cache in the background.

FEOMS uses the Drive Changes API to detect updates and downloads new or changed tracks. It verifies the size and available checksums or revisions, reuses unchanged files, and keeps the previous offline snapshot available until the new index is published. Track IDs are stable across renames and distinguish files with the same name. Downloaded music remains playable offline after disconnecting Google Drive. On phones, sync runs while FEOMS is active and checks for changes when the app returns to the foreground. [Google Drive API v3](https://developers.google.com/workspace/drive/api/guides/manage-downloads)

### Google Cloud setup

Enable the **Google Drive API** in your Google Cloud project. Configure the OAuth consent screen, add test accounts if your project is in Testing mode, and register a client for each platform you use. FEOMS uses the restricted `https://www.googleapis.com/auth/drive` scope to read and write the dedicated folder. Google's verification requirements apply to public distribution. [Google Drive scopes](https://developers.google.com/workspace/drive/api/guides/api-specific-auth)

| Platform | Configure the client |
| --- | --- |
| Desktop | Create a **Desktop app** client. Save the downloaded JSON with the `installed` field as `google-client.json` beside `agent.json`, or set `FEOMS_GOOGLE_CLIENT_CONFIG` to its path. FEOMS uses browser consent, PKCE, and a loopback callback. |
| Android | Create an **Android** client for `app.feoms.player` and the SHA-1 fingerprint of the build's signing certificate. Set `ORG_GRADLE_PROJECT_feomsGoogleDriveConfigured=true` when building. Google Play services handles consent. |
| iOS | Create an **iOS** client for bundle ID `app.feoms.player`. In `src-tauri/gen/apple/FEOMS.local.xcconfig`, set `FEOMS_GOOGLE_IOS_CLIENT_ID` and `FEOMS_GOOGLE_IOS_REVERSED_CLIENT_ID`, then rebuild. |

On desktop, FEOMS stores the refresh token in `google-token.json` next to `agent.json` with mode `0600` on Unix. iOS uses Keychain and Android uses Google Play services. If you upgrade from a desktop build that used Keychain, reconnect Google Drive once. The existing offline cache remains available. Agent access uses a separate temporary token. [Installed app OAuth](https://developers.google.com/identity/protocols/oauth2/native-app) · [Android authorization](https://developer.android.com/identity/authorization)

### Mobile builds

Install the mobile SDKs from the [Tauri setup guide](https://v2.tauri.app/start/prerequisites/) and run `npm ci`. The native projects are in `src-tauri/gen/`.

- **Android** uses JDK 21, the Android SDK and NDK, and Android 8.0 (API 26) or later. Build an arm64 debug APK with `npm run tauri -- android build --debug --apk --target aarch64 --ci`. Google sign-in requires Play services.
- **iOS** requires Xcode on macOS. Build the simulator app with `FEOMS_DIRECT_BUILD=1 xcodebuild -project src-tauri/gen/apple/feoms.xcodeproj -scheme feoms_iOS -configuration debug -sdk iphonesimulator -destination "generic/platform=iOS Simulator" build`. Installing on an iPhone requires a build signed by your Apple development team.

## Audio formats and quality

FEOMS detects formats from file contents and selects the first audio stream. Supported desktop formats depend on the FFmpeg and libmpv builds. Mobile uses Symphonia decoders and Rodio/CPAL for output. FEOMS plays originals without creating a lossy intermediate copy. The actual output sample rate depends on the device and OS.

The library shows the source codec, sample rate, bitrate, duration, channel count, and bit depth where available. The `≈` mark indicates an estimated bitrate, including the average shown for MP3. When a desktop stream with embedded artwork has no reported bitrate, FEOMS estimates it from the audio packets and stream duration.

## Playback and device history

Search the cached library by title, artist, or album. Use the player to pause, skip between tracks, or seek within the current recording. At the end of a track, playback continues with the next track in library order. The last track ends the sequence.

History shows when each session started, which track played, how long it played, and the total listening time on this device. Pausing and resuming keep the same session. Starting the track again creates a new one. Seeking changes the playhead without adding the skipped interval. FEOMS periodically saves progress during playback and flushes it on transport changes and normal shutdown. A sudden process termination can lose progress since the last checkpoint.

Each installation stores its library and history in `listening.sqlite3` in the application data directory. Track metadata includes the title, artist, album, and source audio properties when available. History retains the metadata from playback, including for tracks later removed from the library. The first launch imports the previous `library.json` index in a single transaction, so existing offline music remains accessible. FEOMS keeps listening history on the device and syncs music through Google Drive.

## Agent control

MCP gives an agent access to the live player, cached library, and Google Drive operations.

### Desktop over stdio

Register `feoms-mcp` as a local stdio server in your MCP client. Use the absolute path to the helper in your desktop build. The macOS bundle path is shown below.

```json
{
  "mcpServers": {
    "feoms": {
      "command": "/absolute/path/to/FEOMS.app/Contents/MacOS/feoms-mcp"
    }
  }
}
```

On Linux use `feoms-mcp` and on Windows use `feoms-mcp.exe`. The helper lists tools even when the player is closed. Open FEOMS to run tools and read resources. The helper refreshes connection details on each request. On macOS and Linux, you can point it at a different profile with an absolute `FEOMS_DATA_DIR`.

Google Drive authorization, uploads, and sync may need a longer MCP client timeout. The helper allows one hour by default. Set `FEOMS_MCP_TIMEOUT_SECS` to change it. If a response is lost, check the app state before retrying.

### Streamable HTTP on desktop and mobile

Open the agent connection panel in FEOMS and reveal the address and token. Set that MCP address and `Authorization: Bearer <token>` in your client. The app listens on `127.0.0.1`, so the client must run on the same device. Refresh the connection details after restarting FEOMS. Keep the player in the foreground on mobile.

HTTP supports MCP `2025-11-25`, `2025-06-18`, and `2025-03-26`. Send requests to `/mcp` with `Content-Type: application/json` and `Accept: application/json, text/event-stream`. After initialization, current clients send the negotiated version in `MCP-Protocol-Version`. The server responds in JSON and acknowledges notifications with an empty `202`. Desktop stdio also supports `2024-11-05`.

### Tools and resources

| Area | MCP tools |
| --- | --- |
| Player | `get_playback_state`, `play_track`, `pause_playback`, `resume_playback`, `stop_playback`, `previous_track`, `next_track`, `seek_playback` |
| Listening history | `get_listening_history` |
| Library | `get_library`, `get_library_revision`, `set_local_folder` (desktop), `refresh_library`, `is_mobile` |
| Google Drive | `get_drive_status`, `check_drive_changes`, `connect_google_drive`, `disconnect_google_drive`, `list_drive_folders`, `ensure_feoms_drive_folder`, `sync_drive`, `upload_tracks_to_drive` (desktop) |

`get_library` searches titles, artists, and albums with `query`. Pass `next_offset` as `offset` to continue. Set `limit` from 1 to 200, with 50 as the default. Pass a track's `id` to `play_track`. Uploads take absolute paths on the FEOMS device and report per-file results plus any sync error.

The resources `feoms://state`, `feoms://library`, and `feoms://drive/status` return full JSON snapshots.

### JSON API

The desktop discovery file contains `url`, `mcp_url`, and the temporary `token`.

| OS | File |
| --- | --- |
| macOS | `~/Library/Application Support/app.feoms.player/agent.json` |
| Linux | `$XDG_DATA_HOME/app.feoms.player/agent.json` (defaults to `~/.local/share/app.feoms.player/agent.json`) |
| Windows | `%LOCALAPPDATA%\app.feoms.player\agent.json` |

For the original JSON API, POST to `url` with `Authorization: Bearer <token>` and `Content-Type: application/json`. Read the discovery file again after restarting the player. This Python example reads playback state on macOS.

```python
import json
from pathlib import Path
from urllib.request import Request, urlopen

path = Path.home() / "Library/Application Support/app.feoms.player/agent.json"
connection = json.loads(path.read_text())
request = Request(connection["url"], data=b'{"op":"state"}', headers={
    "Authorization": "Bearer " + connection["token"],
    "Content-Type": "application/json",
})
with urlopen(request) as response:
    print(json.load(response))
```

| Command | Result |
| --- | --- |
| `drive_status` | OAuth availability, connection, `needs_reconnect`, active and writable folder details, and sync status. |
| `drive_check` | Schedule an automatic Drive check and return immediately. |
| `drive_connect` / `drive_disconnect` | Start system consent or disconnect the account. |
| `drive_ensure_folder` | Find or create the dedicated FEOMS folder and sync it. |
| `drive_upload` | Upload original audio from the absolute paths in `paths` and update the cache. |
| `drive_folders` | List subfolders for a `parent` ID. Use `root` for My Drive. |
| `drive_sync` | Sync the `folder` ID. Use `null` for the active Drive collection or the dedicated folder. |
| `set_folder` | Select and index the absolute local `path` on desktop. |
| `library` / `refresh` | Read the current index or rescan its source. |
| `revision` | Read the index revision in the running process. |
| `play` | Play a track by its `id`. |
| `pause` / `resume` / `stop` | Control playback and return its state. |
| `previous` / `next` | Play the adjacent track in library order. |
| `seek` | Set `position_secs` on the current track. |
| `listening_history` | Return `total_ms`, `total_sessions`, and the newest sessions on this device. Use `offset` and `limit` (default 50, maximum 200) to page through the history. |
| `state` | Read playback phase, track ID, position, and any error. |

## Architecture

| Layer | Responsibility |
| --- | --- |
| Presentation (`ui/`, `src-tauri/src/presentation/`) | Tauri window, system dialogs, local HTTP and MCP adapters. |
| Application (`src-tauri/src/application/`) | Shared commands, library and playback state, and ports. |
| Domain (`src-tauri/src/domain.rs`) | Tracks, source audio metadata, library, and playback state. |
| Infrastructure (`src-tauri/src/infrastructure/`) | Google OAuth and Drive API, cache and index storage, and platform audio adapters. Native mobile authorization lives in `src-tauri/plugins/drive-native/`. |

The application wires the adapters in `src-tauri/src/lib.rs`. See [Contributing](CONTRIBUTING.md) for tests, CI, and the release process.

## License

FEOMS was created by Erik Gajiumarovi. Copyright © 2026 Erik Gajiumarovi.

FEOMS is licensed under the [GNU Affero General Public License v3.0](LICENSE), SPDX `AGPL-3.0-only`. Third-party components retain their own licenses. The AGPL applies to distributed derivative works as a whole and requires offering the corresponding source to users of modified versions they interact with over the network. For independent clients communicating over API or MCP, applicability depends on whether the integration forms a single derivative work. [GNU license FAQ](https://www.gnu.org/licenses/gpl-faq.html#MereAggregation)
