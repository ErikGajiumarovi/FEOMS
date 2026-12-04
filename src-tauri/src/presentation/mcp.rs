use serde_json::{json, Map, Value};

pub const LATEST: &str = "2025-11-25";
pub const MARCH: &str = "2025-03-26";
pub const ACCEPT: &str = "application/json, text/event-stream";
pub const MAX_FRAME: usize = 64 * 1024;
pub const MAX_ACTIVE: usize = 16;

pub fn supports(version: &str, stdio: bool) -> bool {
    matches!(version, LATEST | "2025-06-18" | MARCH) || stdio && version == "2024-11-05"
}

#[derive(Clone, Copy)]
enum Argument {
    Text,
    Integer { min: u64, max: u64 },
    SignedInteger,
    Seconds,
    Float { min: f64, max: f64 },
    Boolean,
    Paths,
    Enum(&'static [&'static str]),
    FloatArray { len: usize, min: f64, max: f64 },
}

impl Argument {
    fn schema(self) -> Value {
        match self {
            Self::Text => json!({"type": "string"}),
            Self::Float { min, max } => json!({"type": "number", "minimum": min, "maximum": max}),
            Self::Boolean => json!({"type": "boolean"}),
            Self::Seconds => json!({"type":"number", "minimum":0}),
            Self::Integer { min, max } => {
                json!({"type": "integer", "minimum": min, "maximum": max})
            }
            Self::SignedInteger => json!({
                "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX
            }),
            Self::Paths => json!({"type": "array", "items": {"type": "string"}, "minItems": 1}),
            Self::Enum(choices) => json!({"type": "string", "enum": choices}),
            Self::FloatArray { len, min, max } => json!({
                "type": "array", "minItems": len, "maxItems": len,
                "items": Self::Float { min, max }.schema()
            }),
        }
    }

    fn normalize(self, field: &str, value: &Value) -> Result<Value, String> {
        match self {
            Self::Float { min, max }
                if value.as_f64().is_some_and(|n| (min..=max).contains(&n)) =>
            {
                Ok(value.clone())
            }
            Self::Float { min, max } => {
                Err(format!("{field} must be a number from {min} to {max}"))
            }
            Self::Boolean if value.is_boolean() => Ok(value.clone()),
            Self::Boolean => Err(format!("{field} must be a boolean")),
            Self::Text if value.is_string() => Ok(value.clone()),
            Self::Text => Err(format!("{field} must be a string")),
            Self::Seconds if value.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0) => {
                Ok(value.clone())
            }
            Self::Seconds => Err(format!(
                "{field} must be a non-negative position in seconds"
            )),
            Self::Integer { min, max } => {
                if let Some(value) = value.as_u64() {
                    return if (min..=max).contains(&value) {
                        Ok(json!(value))
                    } else {
                        Err(format!("{field} must be an integer from {min} to {max}"))
                    };
                }
                // JSON Schema treats mathematically integral values such as 1.0 as integers.
                let value = value
                    .as_f64()
                    .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n < u64::MAX as f64)
                    .map(|n| n as u64)
                    .filter(|n| (min..=max).contains(n))
                    .ok_or_else(|| format!("{field} must be an integer from {min} to {max}"))?;
                Ok(json!(value))
            }
            Self::SignedInteger => value
                .as_f64()
                .filter(|n| {
                    n.fract() == 0.0 && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(n)
                })
                .map(|n| json!(n as i32))
                .ok_or_else(|| format!("{field} must be a signed 32-bit integer")),
            Self::Paths
                if value.as_array().is_some_and(|paths| {
                    !paths.is_empty() && paths.iter().all(Value::is_string)
                }) =>
            {
                Ok(value.clone())
            }
            Self::Paths => Err(format!("{field} must be a non-empty array of strings")),
            Self::Enum(choices) if value.as_str().is_some_and(|text| choices.contains(&text)) => {
                Ok(value.clone())
            }
            Self::Enum(choices) => Err(format!("{field} must be one of: {}", choices.join(", "))),
            Self::FloatArray { len, min, max }
                if value.as_array().is_some_and(|values| {
                    values.len() == len
                        && values
                            .iter()
                            .all(|value| value.as_f64().is_some_and(|n| (min..=max).contains(&n)))
                }) =>
            {
                Ok(value.clone())
            }
            Self::FloatArray { len, min, max } => Err(format!(
                "{field} must contain exactly {len} numbers from {min} to {max}"
            )),
        }
    }
}

type Field = (&'static str, Argument, bool);

#[derive(Clone, Copy)]
enum ToolEffect {
    ReadLocal,
    ReadDrive,
    Local,
    Drive,
}

struct Tool {
    name: &'static str,
    command: &'static str,
    description: &'static str,
    fields: &'static [Field],
    effect: ToolEffect,
}

use Argument::{Boolean, Enum, Float, FloatArray, Integer, Paths, Seconds, SignedInteger, Text};
use ToolEffect::{Drive, Local, ReadDrive, ReadLocal};

const INDEX: Argument = Integer {
    min: 0,
    max: u32::MAX as u64,
};
const PAGE_SIZE: Argument = Integer { min: 1, max: 200 };
const REVISION: Argument = Integer {
    min: 0,
    max: u64::MAX,
};
const LIBRARY_SORT_BY: Argument = Enum(&[
    "title",
    "artist",
    "album",
    "duration",
    "quality",
    "recently_played",
    "most_played",
]);

const TOOLS: &[Tool] = &[
    tool("is_mobile", "is_mobile", "Check whether FEOMS is running on Android or iOS.", &[], ReadLocal),
    tool("get_playback_state", "state", "Read the live player phase, track ID, source position, volume and mute state.", &[], ReadLocal),
    tool("play_track", "play", "Play a track by the ID returned in get_library. Pass expected_source_key to verify the track belongs to the same library source.", &[
        ("id", Text, true), ("expected_source_key", Text, false),
    ], Local),
    tool("pause_playback", "pause", "Pause playback.", &[], Local),
    tool("resume_playback", "resume", "Resume paused playback.", &[], Local),
    tool("stop_playback", "stop", "Stop playback.", &[], Local),
    tool("next_track", "next", "Play the next queued track or advance in the active playback context.", &[], Local),
    tool("previous_track", "previous", "Go back through playback in the active context.", &[], Local),
    tool("seek_playback", "seek", "Move within the current track, keeping its play or pause state.", &[("position_secs", Seconds, true)], Local),
    tool("set_volume", "set_volume", "Set desktop player volume from 0 to 1 and return playback state. Android and iOS use the system media volume.", &[("volume", Float { min: 0.0, max: 1.0 }, true)], Local),
    tool("set_muted", "set_muted", "Mute or unmute desktop player output and return playback state. Android and iOS use the system media volume.", &[("muted", Boolean, true)], Local),
    tool("set_repeat_mode", "set_repeat_mode", "Turn repeat off, repeat the active context, or repeat the current track.", &[("mode", Enum(&["off", "all", "one"]), true)], Local),
    tool("set_shuffle", "set_shuffle", "Enable or disable shuffled playback of the active context.", &[("enabled", Boolean, true)], Local),
    tool("get_audio_settings", "get_audio_settings", "Read playback volume, mute, shuffle, repeat, ReplayGain and equalizer settings.", &[], ReadLocal),
    tool("set_replay_gain", "set_replay_gain", "Choose volume normalization using track or album ReplayGain tags, or turn it off.", &[("mode", Enum(&["off", "track", "album"]), true)], Local),
    tool("set_equalizer", "set_equalizer", "Enable or disable the equalizer and select a preset. Supply ten band gains in dB for the custom preset.", &[
        ("enabled", Boolean, true),
        ("preset", Enum(&["flat", "bass_boost", "vocal", "acoustic", "electronic", "rock", "classical", "late_night", "custom"]), true),
        ("bands", FloatArray { len: 10, min: -12.0, max: 12.0 }, false),
    ], Local),
    tool("play_context", "play_context", "Start playback in a library, album, artist, genre, favorites, playlist, smart playlist or explicit track list. Use id or name to select a collection and start_track_id to start within it.", &[
        ("kind", Enum(&["library", "album", "artist", "genre", "favorites", "playlist", "smart_playlist", "custom"]), true),
        ("id", Text, false), ("name", Text, false), ("track_ids", Paths, false), ("start_track_id", Text, false),
    ], Local),
    tool("resume_last_playback", "resume_last_playback", "Play the last saved track from its saved position if the track is still in the active library.", &[], Local),
    tool("get_queue", "get_queue", "Read manually queued tracks, the active playback context and its position.", &[], ReadLocal),
    tool("enqueue_tracks", "queue_add", "Add active library track IDs to the manual queue. Omit position to append, or use next to play them before existing queue entries.", &[
        ("track_ids", Paths, true), ("position", Enum(&["next", "end"]), false),
    ], Local),
    tool("remove_from_queue", "queue_remove", "Remove a manual queue item by item_id or zero-based index.", &[("item_id", Text, false), ("index", INDEX, false)], Local),
    tool("move_queue_item", "queue_move", "Move a queue item by item_id or zero-based from index. Set to for an absolute index or delta for a relative move. Set expected_revision to reject a stale queue snapshot.", &[
        ("from", INDEX, false), ("to", INDEX, false), ("item_id", Text, false), ("delta", SignedInteger, false), ("expected_revision", REVISION, false),
    ], Local),
    tool("clear_queue", "queue_clear", "Clear manually queued tracks.", &[], Local),
    tool("play_queue_item", "queue_play_item", "Play and consume a manual queue item by item_id while preserving the playback context. Pass expected_revision to reject a stale queue snapshot.", &[
        ("item_id", Text, true), ("expected_revision", REVISION, false),
    ], Local),
    tool("play_context_index", "queue_play_context_index", "Play the exact occurrence at a zero-based index in get_queue.context_tracks while preserving the manual queue. Pass expected_revision to reject a stale queue snapshot.", &[
        ("index", INDEX, true), ("expected_revision", REVISION, false),
    ], Local),
    tool("get_favorites", "get_favorites", "Read favorite tracks available in the active library.", &[], ReadLocal),
    tool("set_favorite", "set_favorite", "Set or remove a track's favorite flag.", &[("track_id", Text, true), ("favorite", Boolean, true)], Local),
    tool("toggle_favorite", "toggle_favorite", "Toggle a track's favorite flag. In a shared profile, reuse request_id (UUID) to retry the same logical request.", &[("track_id", Text, true),("request_id",Text,false)], Local),
    tool("list_playlists", "list_playlists", "List saved playlist summaries for this device.", &[], ReadLocal),
    tool("get_playlist", "get_playlist", "Read a saved playlist and its ordered entries, including unavailable tracks.", &[("id", Text, true)], ReadLocal),
    tool("create_playlist", "create_playlist", "Create a saved playlist with an optional description.", &[("name", Text, true), ("description", Text, false)], Local),
    tool("update_playlist", "update_playlist", "Set a saved playlist's name and description. Omit description to clear it.", &[("id", Text, true), ("name", Text, true), ("description", Text, false)], Local),
    tool("delete_playlist", "delete_playlist", "Delete a saved playlist.", &[("id", Text, true)], Local),
    tool("add_to_playlist", "add_to_playlist", "Append active library tracks to a playlist in the supplied order.", &[("playlist_id", Text, true), ("track_ids", Paths, true)], Local),
    tool("remove_from_playlist", "remove_from_playlist", "Remove a single playlist entry by its item_id.", &[("playlist_id", Text, true), ("item_id", Text, true)], Local),
    tool("reorder_playlist", "reorder_playlist", "Move a playlist entry by item_id or zero-based from index. Set to for an absolute index or delta for a relative move.", &[
        ("playlist_id", Text, true), ("from", INDEX, false), ("to", INDEX, false), ("item_id", Text, false), ("delta", SignedInteger, false),
    ], Local),
    tool("play_playlist", "play_playlist", "Play the available tracks in a playlist. Start at a track ID or select a specific occurrence with start_item_id.", &[
        ("playlist_id", Text, true), ("start_track_id", Text, false), ("start_item_id", Text, false),
    ], Local),
    tool("export_playlist_m3u", "export_playlist_m3u", "Return a suggested filename and UTF-8 M3U8 content for a playlist.", &[("playlist_id", Text, true)], ReadLocal),
    tool("import_playlist_m3u", "import_playlist_m3u", "Create a named playlist from UTF-8 M3U or M3U8 text and report entries unmatched in the active library.", &[("name", Text, true), ("content", Text, true)], Local),
    tool("get_smart_playlist", "get_smart_playlist", "Read tracks in an automatically generated collection.", &[
        ("kind", Enum(&["favorites", "most_played", "recently_played", "unplayed", "hi_res_lossless"]), true),
    ], ReadLocal),
    tool("list_albums", "list_albums", "List albums in the active library with album keys and source quality summaries, including the personal album Избранное.", &[], ReadLocal),
    tool("get_album_tracks", "get_album_tracks", "Read an album's tracks in playback order by key from list_albums.", &[("id", Text, true)], ReadLocal),
    tool("set_album_track", "set_album_track", "Add or remove a track in the personal album Избранное (personal:favorites). Set included to the desired membership.", &[
        ("id", Text, true), ("track_id", Text, true), ("included", Boolean, true),
    ], Local),
    tool("list_artists", "list_artists", "List artists in the active library with track and album counts.", &[], ReadLocal),
    tool("list_genres", "list_genres", "List tagged genres in the active library with track counts.", &[], ReadLocal),
    tool("get_listening_history", "listening_history", "Read this device's listening totals and recent sessions with their track metadata. Filter by title, artist or album. Newest first, default page size 50.", &[
        ("query", Text, false), ("offset", INDEX, false), ("limit", PAGE_SIZE, false),
    ], ReadLocal),
    tool("get_listening_stats", "listening_stats", "Read listening totals, top tracks, artists and albums, and daily activity. Omit days for all time. Limit defaults to 10 per top list. Set include_track_metrics for counts, time and last start keyed by active library track ID. An absent ID has no plays in the period.", &[
        ("days", Integer { min: 1, max: 3650 }, false), ("limit", Integer { min: 1, max: 100 }, false),
        ("include_track_metrics", Boolean, false),
    ], ReadLocal),
    tool("delete_history_entry", "delete_history_entry", "Delete one listening session from the active profile. In a shared profile, this deletion syncs to other devices.", &[("session_id", Text, true)], Local),
    tool("get_library", "library_query", "Read cached tracks with source audio metadata. Filter and sort the matches, and page the results. Set around_track_id to read the page containing that track if it matches the filters. Default page size is 50.", &[
        ("query", Text, false),
        ("artist", Text, false), ("album", Text, false), ("genre", Text, false), ("codec", Text, false),
        ("lossless_only", Boolean, false), ("hi_res_only", Boolean, false), ("favorites_only", Boolean, false),
        ("sort_by", LIBRARY_SORT_BY, false),
        ("sort_dir", Enum(&["asc", "desc"]), false),
        ("offset", INDEX, false), ("limit", PAGE_SIZE, false),
        ("around_track_id", Text, false),
    ], ReadLocal),
    tool("play_library_query", "play_library_query", "Play all tracks matching the library filters in the requested sort order. Optionally set the first track and context name.", &[
        ("query", Text, false),
        ("artist", Text, false), ("album", Text, false), ("genre", Text, false), ("codec", Text, false),
        ("lossless_only", Boolean, false), ("hi_res_only", Boolean, false), ("favorites_only", Boolean, false),
        ("sort_by", LIBRARY_SORT_BY, false), ("sort_dir", Enum(&["asc", "desc"]), false),
        ("start_track_id", Text, false), ("name", Text, false),
    ], Local),
    tool("get_track_artwork", "get_track_artwork", "Read embedded artwork availability and metadata for a cached track. Set include_data to true for base64 image data.", &[("id", Text, true), ("include_data", Boolean, false)], ReadLocal),
    tool("get_track_lyrics", "get_track_lyrics", "Read lyrics available for a cached track, including timing when present.", &[("id", Text, true)], ReadLocal),
    tool("get_storage_info", "get_storage_info", "Read local database and library storage usage, duration and format counts.", &[], ReadLocal),
    tool("get_library_revision", "revision", "Read the current library revision in this FEOMS process.", &[], ReadLocal),
    tool("get_drive_downloads", "drive_downloads", "Read per-track download states and byte counts. By default the page follows the active transfer. Set offset to inspect another part of the queue.", &[
        ("offset", INDEX, false),
        ("limit", PAGE_SIZE, false),
    ], ReadLocal),
    tool("get_drive_status", "drive_status", "Read Google Drive connection, folders and sync status.", &[], ReadLocal),
    tool("get_personal_sync_status", "personal_sync_status", "Read the active personal profile, Drive authorization, pending operations, and repair status.", &[], ReadLocal),
    tool("preview_personal_sync", "personal_sync_preview", "Read the verified Google account and count which local records are eligible to import.", &[], ReadDrive),
    tool("enable_personal_sync", "personal_sync_enable", "Select an explicitly authorized Google profile. Set account to the verified key from preview, and import to explicitly include eligible local data.", &[("account",Text,true),("import",Boolean,true)], Drive),
    tool("use_local_personal_profile", "personal_sync_disable", "Switch to the device-only profile. Retain the Google profile and its unsent operations.", &[], Local),
    tool("sync_personal_data", "personal_sync_now", "Reconcile the selected profile with Google Drive and publish pending personal operations.", &[], Drive),
    tool("backup_personal_data", "personal_sync_snapshot", "Publish a verified SQLite recovery snapshot for the selected profile.", &[], Drive),
    tool("recover_personal_data", "personal_sync_recover", "Explicitly restore missing data from this local replica to its Google account after verified Drive loss. Pass the account key shown in sync status.", &[("account",Text,true)], Drive),
    tool("list_personal_resume_devices", "personal_sync_devices", "List saved playback positions from other installations of the selected profile.", &[], ReadLocal),
    tool("resume_from_personal_device", "resume_personal_device", "Continue playback at the saved position of the selected installation.", &[("installation",Text,true)], Local),
    tool("check_drive_changes", "drive_check", "Wake the automatic Drive check. Returns immediately. Use get_drive_status to observe sync.", &[], Drive),
    tool("connect_google_drive", "drive_connect", "Start Google Drive authorization. The user may need to consent in the system UI.", &[], Drive),
    tool("disconnect_google_drive", "drive_disconnect", "Disconnect Google Drive and retain the downloaded library.", &[], Drive),
    tool("list_drive_folders", "drive_folders", "List direct child folders for a Drive folder ID. Defaults to My Drive.", &[("parent", Text, false)], ReadDrive),
    tool("ensure_feoms_drive_folder", "drive_ensure_folder", "Create or reuse the dedicated FEOMS folder in Google Drive and sync its contents.", &[], Drive),
    tool("upload_tracks_to_drive", "drive_upload", "Upload original local audio to the dedicated FEOMS Drive folder (desktop only). Provide absolute paths on the FEOMS device. Read uploaded, failed and sync_error in the result.", &[("paths", Paths, true)], Drive),
    tool("sync_drive", "drive_sync", "Download changes from the given folder ID. Omit folder to sync the active Drive collection or the dedicated FEOMS folder.", &[("folder", Text, false)], Drive),
];

const fn tool(
    name: &'static str,
    command: &'static str,
    description: &'static str,
    fields: &'static [Field],
    effect: ToolEffect,
) -> Tool {
    Tool {
        name,
        command,
        description,
        fields,
        effect,
    }
}

impl Tool {
    fn definition(&self, version: &str) -> Value {
        let properties = self
            .fields
            .iter()
            .map(|(name, kind, _)| ((*name).into(), kind.schema()))
            .collect::<Map<_, _>>();
        let required: Vec<_> = self
            .fields
            .iter()
            .filter_map(|(name, _, required)| required.then_some(name))
            .collect();
        let mut tool = json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": {"type": "object", "properties": properties, "required": required, "additionalProperties": false}
        });
        if version != "2024-11-05" {
            tool["annotations"] = json!({
                "readOnlyHint": matches!(self.effect, ReadLocal | ReadDrive),
                "openWorldHint": matches!(self.effect, ReadDrive | Drive),
            });
        }
        tool
    }

    fn arguments(&self, arguments: &Map<String, Value>) -> Result<Map<String, Value>, String> {
        let mut normalized = Map::new();
        for (key, value) in arguments {
            let (_, kind, _) = self
                .fields
                .iter()
                .find(|(name, _, _)| name == key)
                .ok_or_else(|| format!("Unknown argument: {key}"))?;
            normalized.insert(key.clone(), kind.normalize(key, value)?);
        }
        for (key, _, required) in self.fields {
            if *required && !arguments.contains_key(*key) {
                return Err(format!("Missing required argument: {key}"));
            }
        }
        Ok(normalized)
    }

    fn command(&self, arguments: &Map<String, Value>) -> Value {
        let mut command = arguments.clone();
        let default = match self.command {
            "drive_folders" => Some(("parent", json!("root"))),
            "queue_add" => Some(("position", json!("end"))),
            "get_track_artwork" => Some(("include_data", json!(false))),
            _ => None,
        };
        if let Some((key, value)) = default {
            command.entry(key).or_insert(value);
        }
        command.insert("op".into(), json!(self.command));
        Value::Object(command)
    }
}

const RESOURCES: &[(&str, &str, &str)] = &[
    ("feoms://state", "Playback state", "state"),
    ("feoms://library", "Complete cached library", "library"),
    (
        "feoms://drive/status",
        "Google Drive status",
        "drive_status",
    ),
    ("feoms://queue", "Playback queue", "get_queue"),
    ("feoms://playlists", "Saved playlists", "list_playlists"),
    ("feoms://favorites", "Favorite tracks", "get_favorites"),
    ("feoms://stats", "Listening statistics", "listening_stats"),
    (
        "feoms://personal-sync",
        "Personal data sync",
        "personal_sync_status",
    ),
    (
        "feoms://audio-settings",
        "Audio settings",
        "get_audio_settings",
    ),
    ("feoms://storage", "Local storage usage", "get_storage_info"),
];

pub fn parse(bytes: &[u8]) -> Result<Value, Value> {
    serde_json::from_slice(bytes).map_err(|_| error(Value::Null, -32700, "Parse error"))
}

pub fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn request_id(value: &Value) -> Option<&Value> {
    value
        .get("id")
        .filter(|id| id.is_string() || id.is_i64() || id.is_u64())
}

pub fn requested_version(value: &Value) -> Option<&str> {
    if value.get("jsonrpc")?.as_str()? != "2.0"
        || value.get("method")?.as_str()? != "initialize"
        || value.get("result").is_some()
        || value.get("error").is_some()
    {
        return None;
    }
    request_id(value)?;
    let params = value.get("params")?;
    params.get("capabilities")?.as_object()?;
    let info = params.get("clientInfo")?;
    info.get("name")?.as_str()?;
    info.get("version")?.as_str()?;
    params.get("protocolVersion")?.as_str()
}

pub fn dispatch(
    value: Value,
    version: &str,
    stdio: bool,
    execute: impl Fn(Value) -> Result<Value, String>,
) -> Option<Value> {
    if let Value::Array(batch) = value {
        if version != MARCH
            || batch.is_empty()
            || batch.iter().any(|item| item["method"] == "initialize")
        {
            return Some(error(Value::Null, -32600, "Invalid batch"));
        }
        let replies: Vec<_> = batch
            .into_iter()
            .filter_map(|item| dispatch_one(item, version, stdio, &execute))
            .collect();
        return (!replies.is_empty()).then_some(Value::Array(replies));
    }
    dispatch_one(value, version, stdio, &execute)
}

fn dispatch_one(
    value: Value,
    version: &str,
    stdio: bool,
    execute: &impl Fn(Value) -> Result<Value, String>,
) -> Option<Value> {
    let id = request_id(&value).cloned();
    let invalid = || Some(error(Value::Null, -32600, "Invalid request"));
    if value["jsonrpc"] != "2.0" || (value.get("id").is_some() && id.is_none()) {
        return invalid();
    }
    let has_result = value.get("result").is_some();
    let has_error = value.get("error").is_some();
    let Some(method) = value["method"].as_str() else {
        return if value.get("method").is_none() && id.is_some() && has_result != has_error {
            None
        } else {
            invalid()
        };
    };
    if has_result || has_error {
        return invalid();
    }
    let id = id?;
    let bad_params = || error(id.clone(), -32602, "Invalid parameters");
    let empty = Map::new();
    let params = match value.get("params") {
        Some(Value::Object(params)) => params,
        None => &empty,
        _ => return Some(bad_params()),
    };
    let result = match method {
        "initialize" => {
            let Some(requested) = requested_version(&value) else {
                return Some(bad_params());
            };
            json!({
                "protocolVersion": if supports(requested, stdio) { requested } else { LATEST },
                "capabilities": {"tools": {}, "resources": {}},
                "serverInfo": {"name": "feoms", "version": env!("CARGO_PKG_VERSION")}
            })
        }
        "ping" => json!({}),
        "tools/list" if !params.contains_key("cursor") => {
            json!({"tools": TOOLS.iter().map(|tool| tool.definition(version)).collect::<Vec<_>>()})
        }
        "resources/list" if !params.contains_key("cursor") => {
            json!({"resources": RESOURCES.iter().map(|(uri, name, _)| json!({
                "uri": uri, "name": name, "mimeType": "application/json"
            })).collect::<Vec<_>>()})
        }
        "resources/templates/list" if !params.contains_key("cursor") => {
            json!({"resourceTemplates": []})
        }
        "tools/list" | "resources/list" | "resources/templates/list" => return Some(bad_params()),
        "resources/read" => {
            let Some(uri) = params.get("uri").and_then(Value::as_str) else {
                return Some(bad_params());
            };
            let Some((_, _, op)) = RESOURCES.iter().find(|(known, _, _)| *known == uri) else {
                return Some(error(id, -32002, "Resource not found"));
            };
            match execute(json!({"op": op})) {
                Ok(value) => {
                    json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": value.to_string()}]})
                }
                Err(message) => return Some(error(id, -32000, &message)),
            }
        }
        "tools/call" => {
            let Some(tool) = params
                .get("name")
                .and_then(Value::as_str)
                .and_then(|name| TOOLS.iter().find(|tool| tool.name == name))
            else {
                return Some(bad_params());
            };
            let arguments = match params.get("arguments") {
                Some(Value::Object(arguments)) => arguments,
                None => &empty,
                _ => return Some(bad_params()),
            };
            let arguments = match tool.arguments(arguments) {
                Ok(arguments) => arguments,
                Err(message) if version == LATEST => return Some(reply(id, tool_error(&message))),
                Err(message) => return Some(error(id, -32602, &message)),
            };
            let command = tool.command(&arguments);
            match execute(command) {
                Ok(value) => {
                    let value = tool_result(tool.command, value);
                    if matches!(version, LATEST | "2025-06-18") {
                        let object = if value.is_object() {
                            value
                        } else {
                            json!({"value": value})
                        };
                        json!({"content": [{"type": "text", "text": object.to_string()}], "structuredContent": object})
                    } else {
                        json!({"content": [{"type": "text", "text": value.to_string()}]})
                    }
                }
                Err(message) => tool_error(&message),
            }
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(reply(id, result))
}

fn reply(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn tool_error(message: &str) -> Value {
    json!({"isError": true, "content": [{"type": "text", "text": message}]})
}

fn tool_result(op: &str, value: Value) -> Value {
    match op {
        "drive_sync" => json!({
            "folder": value["folder"],
            "drive": value["drive"],
            "skipped": value["skipped"],
            "track_count": value["tracks"].as_array().map(Vec::len)
        }),
        _ => value,
    }
}
