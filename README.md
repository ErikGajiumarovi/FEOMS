# FEOMS — Fuck Every Other Music Service

FEOMS is a local-first music player for desktop, Android, and iOS. It syncs original audio files from Google Drive and plays from a private on-device cache. You and your AI agent can control the same player and browse the same library.

## Install on macOS

### Homebrew

On Apple silicon, install FEOMS and its playback dependencies through the FEOMS tap:

```sh
brew install --cask erikgajiumarovi/feoms/feoms
```

Quit FEOMS before updating. Run `brew update` and then `brew upgrade --cask erikgajiumarovi/feoms/feoms` to update the Homebrew installation.

### GitHub Releases

On Apple silicon, install the playback dependencies with `brew install mpv ffmpeg`. Once a stable [GitHub release](https://github.com/ErikGajiumarovi/FEOMS/releases) includes the installer, run:

```sh
(
  feoms_installer=$(mktemp) || exit
  trap 'rm -f "$feoms_installer"' EXIT
  curl -fsSLo "$feoms_installer" https://github.com/ErikGajiumarovi/FEOMS/releases/latest/download/install-feoms.sh &&
    /bin/bash "$feoms_installer"
)
```

The installer verifies the release archive and installs `FEOMS.app` in `~/Applications`. Quit FEOMS and run the same command to update that copy. Your library, listening history, and settings stay in application storage. The macOS bundle uses ad hoc signing and has no Apple notarization.

## Desktop setup

1. Install Rust, Node.js, npm, and the [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/) for your platform.
2. Install **libmpv** and **ffprobe**. On macOS, run `brew install mpv ffmpeg`. On Debian or Ubuntu, install `libmpv2` and `ffmpeg`. On Windows 10 (1803 or later) or Windows 11, add `ffprobe.exe` and `libmpv-2.dll` (or `mpv-2.dll`) and its dependencies to `PATH`. Match the library's architecture to FEOMS. Run `ffprobe -protocols` to confirm the build supports the `fd` or `handle` input protocol.
3. From the repository root, run `npm ci` and `npm run dev`. Use `npm run build` to build the desktop application or `npm run build -- --bundles app` for just the macOS app bundle. Playback and indexing still require the audio dependencies at runtime.

Keep the development session running while editing. Tauri reloads the window when files in `ui/` change and rebuilds and restarts the app when Rust files change.

## Google Drive library

Connect your account in FEOMS. The app creates or reuses a dedicated **FEOMS** folder at the root of Google Drive and starts downloading its contents. You can also select another Drive folder for reading. To upload originals, use **Add tracks** on desktop or the `drive_upload` command. On a phone, add tracks to the FEOMS folder using Google Drive. The player checks for changes at startup, after connecting, when connectivity returns, and once per minute while it is running.

FEOMS uses the Drive Changes API to detect updates and downloads new or changed tracks. It verifies the size and available checksums or revisions, reuses unchanged files, and keeps the previous offline snapshot available until the new index is published. Track IDs are stable across renames and distinguish files with the same name. Downloaded music remains playable offline after disconnecting Google Drive. On phones, sync runs while FEOMS is active and checks for changes when the app returns to the foreground. [Google Drive API v3](https://developers.google.com/workspace/drive/api/guides/manage-downloads)

### Google Cloud setup

Enable the **Google Drive API** in your Google Cloud project. Configure the OAuth consent screen, add test accounts if your project is in Testing mode, and register one client per platform in the same project. FEOMS requests the restricted `https://www.googleapis.com/auth/drive` scope for the music library and `https://www.googleapis.com/auth/drive.appdata` for personal data sync. Google's verification requirements apply to public distribution. [Google Drive scopes](https://developers.google.com/workspace/drive/api/guides/api-specific-auth)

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

During a sync, Library and Settings show the download queue with a progress bar for each file. Progress measures bytes written to the device. A check mark means the file passed verification. Cached tracks remain playable while the new collection downloads.

### Personal data sync

In **Settings → Personal data sync**, grant access and preview the connected Google account. Choose whether to import eligible data from this device. The device profile keeps the original records. The shared profile uses its own offline SQLite database and synchronizes listening data, the personal album, playlists, playback preferences and per-device resume positions. Records belonging to other accounts stay in the device profile. On another device, select the same account to join the shared profile.

FEOMS exchanges immutable, compressed operation packages through the account's private `appDataFolder`. The status shows pending changes and the last successful check. A completed check can still leave downloads pending if a package arrives before an earlier operation. Use **Save a copy in Drive** to publish a verified SQLite snapshot. Recovery can resend retained journal operations from the selected local replica after cloud loss.

Deleting a session removes it from the shared history. Earlier cloud packages and snapshots retain their contents. Current versions ignore any retired bookmark records in those copies, and include only their operation digests in new backups. Devices using personal sync should update together. Keep the Google account and the application's Drive data accessible to restore from another installation.

## Audio formats and quality

FEOMS detects formats from file contents and selects the first audio stream. Supported desktop formats depend on the FFmpeg and libmpv builds. Mobile uses Symphonia decoders and Rodio/CPAL for output. FEOMS plays originals without creating a lossy intermediate copy. The actual output sample rate depends on the device and OS.

Track lists show the source codec and duration. Use the **Columns** menu in the library to choose which other properties to show across the app, including sample rate, bit depth, bitrate, channel count, release year, genre, file size, and ReplayGain. The `≈` mark indicates an estimated bitrate, including the average shown for MP3. When a desktop stream with embedded artwork has no reported bitrate, FEOMS estimates it from the audio packets and stream duration.

## Playback and device history

Search the cached library by title, artist, or album, or browse by album, artist, or genre. Filter for lossless or high-resolution tracks. Starting playback from a collection sets the order for the player. Add tracks to play next or at the end of the manual queue. Open the queue to reorder or remove them.

Use the search icon in the player dock to jump to the current track in the open list. If that list has no matching row, FEOMS opens the track's page in the library.

Pause, skip, or seek. Android and iOS use the device's media volume controls. The desktop player provides its own volume and mute controls. Shuffle changes the playback order within the active collection. Repeat can loop the collection or the current track. FEOMS remembers the last track and source position for resuming.

FEOMS follows the system color scheme. In Settings, choose a ten-band equalizer preset or adjust a band by dragging its point on the frequency response plot. With a point focused, the arrow keys adjust its gain by half a decibel. The plot shows the combined equalizer response at a reference sample rate of 48 kHz. ReplayGain can use track or album normalization tags.

Open **Медиатека → Альбомы → Избранное** (Library → Albums → Favorites) to play the personal album. The album button on a track row or in the player adds or removes that track. Previously saved tracks appear there automatically.

Create named playlists, reorder their entries, and start playback from any available entry. Smart playlists include most played, recently played, unplayed, and high-resolution lossless tracks. On desktop, import UTF-8 M3U or M3U8 files and export playlists as M3U8. Import matches entries to the active cached library and reports unmatched entries.

The player dock shows embedded cover artwork. The timeline has its own row above the playback controls. Use the lyrics button to open the text, which follows playback when synced lyrics are available.

### Keyboard shortcuts

| Keys | Action |
| --- | --- |
| Space | Play or pause |
| ← / → | Seek by 5 seconds. Hold Shift to seek by 30 seconds. |
| ↑ / ↓ | Adjust volume by 5 percentage points |
| M | Toggle mute |
| N / P | Next or previous track |
| S / R | Toggle shuffle or cycle repeat |
| L or F | Add or remove the current track in the personal album |
| / | Focus library search |
| Q | Open the queue |
| ? / Esc | Open shortcut help or dismiss a dialog |

### Listening history and statistics

The Library shows listening totals above the track list. Expand **Динамика и рейтинги** (Activity and rankings) for daily listening and the top tracks, artists, and albums. The selected period also applies to the time, session count, and optional last-played date in the track columns. Use **Колонки** (Columns) to choose which metrics to show.

Pausing and resuming keep the same session. Starting the track again creates a new one. Seeking changes the playhead without adding the skipped interval. FEOMS periodically saves progress during playback and flushes it on transport changes and normal shutdown. A sudden process termination can lose progress since the last checkpoint.

Each installation stores its library and history in `listening.sqlite3` in the application data directory. Track metadata includes the title, artist, album, and source audio properties when available. History retains the metadata from playback, including for tracks later removed from the library. The first launch imports a legacy Drive index if one exists. The upgrade drops saved bookmarks and clears the index, history, favorites, playlist entries, and resume point for tracks from the retired local folder source. Original audio files stay on disk. FEOMS keeps listening history on the device and syncs music through Google Drive.

## Agent control

[![M8ven Score](https://m8ven.ai/badge/mcp/erikgajiumarovi-feoms-6k89sd?v=163826e32f9297539b0137635351ba29)](https://m8ven.ai/mcp/erikgajiumarovi-feoms-6k89sd?s=readme)

MCP gives an agent access to the live player, cached library, and Google Drive operations.

In FEOMS Settings, choose **Скопировать инструкцию для ИИ-агента** (Copy instructions for an AI agent), then paste the instructions into an agent running on the same device. The desktop instructions include the local helper when installed and a fallback that reads the current connection details from the app's private data directory. The mobile instructions include the current HTTP connection details. Keep FEOMS open while the agent uses it.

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

On Linux use `feoms-mcp` and on Windows use `feoms-mcp.exe`. The helper lists tools and resources even when the player is closed. Open FEOMS to run tools and read resources. The helper refreshes connection details on each request. On macOS and Linux, you can point it at a different profile with an absolute `FEOMS_DATA_DIR`.

Google Drive authorization, uploads, and sync may need a longer MCP client timeout. The helper allows one hour by default. Set `FEOMS_MCP_TIMEOUT_SECS` to change it. If a response is lost, check the app state before retrying.

### Streamable HTTP on desktop and mobile

For a manual connection, use `mcp_url` and `token` from `agent.json` in the local app data directory on desktop or from the copied instructions on mobile. Set `Authorization: Bearer <token>` in your client. The app listens on `127.0.0.1`, so the client must run on the same device. Refresh the connection details after restarting FEOMS. Keep the player in the foreground on mobile.

HTTP supports MCP `2025-11-25`, `2025-06-18`, and `2025-03-26`. Send requests to `/mcp` with `Content-Type: application/json` and `Accept: application/json, text/event-stream`. After initialization, current clients send the negotiated version in `MCP-Protocol-Version`. The server responds in JSON and acknowledges notifications with an empty `202`. Desktop stdio also supports `2024-11-05`.

### Tools and resources

| Area | MCP tools |
| --- | --- |
| Player | `get_playback_state`, `play_track`, `pause_playback`, `resume_playback`, `stop_playback`, `previous_track`, `next_track`, `seek_playback` |
| Playback context | `play_context`, `resume_last_playback`, `set_repeat_mode`, `set_shuffle` |
| Audio | `get_audio_settings`, `set_volume`, `set_muted`, `set_replay_gain`, `set_equalizer` |
| Queue | `get_queue`, `enqueue_tracks`, `remove_from_queue`, `move_queue_item`, `clear_queue`, `play_queue_item`, `play_context_index` |
| Albums | `list_albums`, `get_album_tracks`, `set_album_track` |
| Playlists | `list_playlists`, `get_playlist`, `create_playlist`, `update_playlist`, `delete_playlist`, `add_to_playlist`, `remove_from_playlist`, `reorder_playlist`, `play_playlist`, `export_playlist_m3u`, `import_playlist_m3u`, `get_smart_playlist` |
| Library and catalog | `get_library`, `play_library_query`, `get_library_revision`, `list_artists`, `list_genres`, `get_storage_info`, `is_mobile` |
| Artwork and lyrics | `get_track_artwork`, `get_track_lyrics` |
| Listening history and stats | `get_listening_history`, `get_listening_stats`, `delete_history_entry` |
| Personal data sync | `get_personal_sync_status`, `preview_personal_sync`, `enable_personal_sync`, `use_local_personal_profile`, `sync_personal_data`, `backup_personal_data`, `recover_personal_data`, `list_personal_resume_devices`, `resume_from_personal_device` |
| Google Drive | `get_drive_status`, `get_drive_downloads`, `check_drive_changes`, `connect_google_drive`, `disconnect_google_drive`, `list_drive_folders`, `ensure_feoms_drive_folder`, `sync_drive`, `upload_tracks_to_drive` (desktop) |

`get_library` searches with `query` and supports `artist`, `album`, `genre`, `codec`, `lossless_only`, `hi_res_only`, and `favorites_only` filters. Use `sort_by` with `title`, `artist`, `album`, `duration`, `quality`, `recently_played`, or `most_played` and `sort_dir` with `asc` or `desc`. Pass `next_offset` as `offset` to continue. Set `limit` from 1 to 200, with 50 as the default. Use `around_track_id` to get the page containing a matching track. If the track falls outside the filters, `offset` still selects the page. Pass a track's `id` to `play_track`. When you have a `source_key` from a queue item or history entry, pass it as `expected_source_key` so playback verifies the track's library source.

`play_library_query` takes the same filters and sorting and plays the complete result set. Use `start_track_id` to begin at a match and `name` to label the playback context.

`enqueue_tracks` appends by default. Pass `position: "next"` to insert at the front. Queue and playlist moves use zero-based indices. `get_track_artwork` returns metadata by default. Pass `include_data: true` for the base64 image. The M3U tools exchange playlist text. Uploads take absolute paths on the FEOMS device and report per-file results plus any sync error.

`play_queue_item` takes an `item_id` from `get_queue.up_next` and consumes that item while keeping the current playback context. `play_context_index` takes a zero-based `index` into `get_queue.context_tracks` and keeps the manual queue. For either tool, pass the snapshot's `revision` as `expected_revision` to reject a stale selection.

| MCP resource | JSON snapshot |
| --- | --- |
| `feoms://state` | Live playback state |
| `feoms://library` | Complete cached library index |
| `feoms://drive/status` | Google Drive connection and sync status |
| `feoms://queue` | Manual queue and active context |
| `feoms://playlists` | Saved playlist summaries |
| `feoms://favorites` | Favorite tracks available in the active library |
| `feoms://stats` | All-time listening statistics with default top-list limits |
| `feoms://audio-settings` | Current audio settings |
| `feoms://storage` | Local storage and library quality counts |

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
| `drive_downloads` | Live transfer queue. Each row includes a Drive file ID, filename, phase (`queued`, `downloading`, or `verified`), and received and total bytes. The default page follows the active transfer. Pass `offset` and `limit` (default 8, maximum 200) to page explicitly. |
| `drive_status` | OAuth availability, connection, `needs_reconnect`, active and writable folder details, and sync status. |
| `drive_check` | Schedule an automatic Drive check and return immediately. |
| `drive_connect` / `drive_disconnect` | Start system consent or disconnect the account. |
| `drive_ensure_folder` | Find or create the dedicated FEOMS folder and sync it. |
| `drive_upload` | Upload original audio from the absolute paths in `paths` and update the cache. |
| `drive_folders` | List subfolders for a `parent` ID. Use `root` for My Drive. |
| `drive_sync` | Sync the `folder` ID. Use `null` for the active Drive collection or the dedicated folder. |
| `library` / `library_query` / `refresh` | Read the complete index, query a sorted page with the same fields as MCP `get_library`, or rescan the active source. |
| `revision` | Read the index revision in the running process. |
| `list_albums` / `list_artists` / `list_genres` | Browse the active catalog. |
| `is_mobile` | Check whether FEOMS is running on Android or iOS. |
| `get_storage_info` | Read database and cache sizes and active library duration and format counts. |
| `play` | Play a track by its `id`. Pass `expected_source_key` to verify its library source. |
| `play_context` | Play a collection or explicit `track_ids`. Set `kind` to `library`, `album`, `artist`, `genre`, `favorites`, `playlist`, `smart_playlist`, or `custom`. Supply `id` or `name` where needed and an optional `start_track_id`. |
| `resume_last_playback` | Resume the saved track and source position. |
| `pause` / `resume` / `toggle_playback` / `stop` | Control playback and return its state. |
| `previous` / `next` | Navigate the active context and manual queue. |
| `seek` | Set `position_secs` on the current track. |
| `state` | Read playback phase, track ID, source position, transport controls, and any error. |
| `get_audio_settings` | Read current volume, mute, repeat, shuffle, ReplayGain, and equalizer settings. |
| `set_volume` / `set_muted` | Set `volume` (0–1) or `muted` (boolean). |
| `set_repeat_mode` / `set_shuffle` | Set repeat `mode` (`off`, `all`, `one`) or shuffle `enabled` (boolean). |
| `set_replay_gain` / `set_equalizer` | Set ReplayGain `mode` (`off`, `track`, `album`), or equalizer `enabled`, `preset`, and optional ten `bands` in dB (−12 to 12). |
| `get_queue` / `queue_clear` | Read the queue and context or clear the manual queue. |
| `queue_add` / `queue_remove` / `queue_move` | Add `track_ids` at `position` (`next` or `end`), remove by `item_id` or `index`, or move an `item_id` or `from` index using `to` or `delta`. Pass `expected_revision` to reject moves based on a stale queue. |
| `queue_play_item` / `queue_play_context_index` | Play and consume a manual queue item by `item_id`, or jump to the occurrence at a zero-based `index` in `context_tracks`. Both accept `expected_revision`. |
| `list_albums` / `get_album_tracks` / `set_album_track` | List album keys, read ordered tracks by `id`, or set `included` for a `track_id` in `personal:favorites`. |
| `get_favorites` / `set_favorite` / `toggle_favorite` | Compatibility commands for the same personal album. |
| `list_playlists` / `get_playlist` | Read summaries or a playlist and its entries by `id`. |
| `create_playlist` / `update_playlist` / `delete_playlist` | Create with `name` and optional `description`, update those fields by `id`, or delete by `id`. |
| `add_to_playlist` / `remove_from_playlist` / `reorder_playlist` | Edit a `playlist_id`. Add `track_ids`, remove an `item_id`, or move an `item_id` or `from` index using `to` or `delta`. |
| `play_playlist` / `export_playlist_m3u` | Play a `playlist_id` with optional `start_track_id` or `start_item_id` for a specific occurrence, or return M3U8 text and filename. |
| `import_playlist_m3u` | Create a playlist from `name` and UTF-8 M3U text in `content`. |
| `get_smart_playlist` | Read `kind` (`favorites`, `most_played`, `recently_played`, `unplayed`, or `hi_res_lossless`). |
| `get_track_artwork` / `get_track_lyrics` | Read artwork or lyrics by track `id`. Set `include_data: false` for artwork metadata without base64 in the JSON API. |
| `listening_history` | Return `total_ms`, `total_sessions`, and the newest sessions on this device. Filter using `query`. Use `offset` and `limit` (default 50, maximum 200) to page through the history. |
| `listening_stats` | Return listening totals, top lists and daily activity. Set optional `days` and top-list `limit`. |
| `delete_history_entry` | Delete one listening session by `session_id`. |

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
