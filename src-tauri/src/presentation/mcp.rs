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
    Seconds,
    Paths,
}

impl Argument {
    fn schema(self) -> Value {
        match self {
            Self::Text => json!({"type": "string"}),
            Self::Seconds => json!({"type":"number", "minimum":0}),
            Self::Integer { min, max } => {
                json!({"type": "integer", "minimum": min, "maximum": max})
            }
            Self::Paths => json!({"type": "array", "items": {"type": "string"}, "minItems": 1}),
        }
    }

    fn normalize(self, field: &str, value: &Value) -> Result<Value, String> {
        match self {
            Self::Text if value.is_string() => Ok(value.clone()),
            Self::Text => Err(format!("{field} must be a string")),
            Self::Seconds if value.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0) => {
                Ok(value.clone())
            }
            Self::Seconds => Err(format!(
                "{field} must be a non-negative position in seconds"
            )),
            Self::Integer { min, max } => {
                // JSON Schema treats mathematically integral values such as 1.0 as integers.
                // All supported bounds fit within the exactly representable integer range of f64.
                let value = value
                    .as_f64()
                    .filter(|n| n.fract() == 0.0 && (*n >= min as f64) && (*n <= max as f64))
                    .ok_or_else(|| format!("{field} must be an integer from {min} to {max}"))?;
                Ok(json!(value as u64))
            }
            Self::Paths
                if value.as_array().is_some_and(|paths| {
                    !paths.is_empty() && paths.iter().all(Value::is_string)
                }) =>
            {
                Ok(value.clone())
            }
            Self::Paths => Err(format!(
                "{field} must contain at least one path, as an array of strings"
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

use Argument::{Integer, Paths, Text};
use ToolEffect::{Drive, Local, ReadDrive, ReadLocal};

const TOOLS: &[Tool] = &[
    tool("is_mobile", "is_mobile", "Check whether FEOMS is running on Android or iOS.", &[], ReadLocal),
    tool("get_playback_state", "state", "Read the live player phase, track ID and position in seconds.", &[], ReadLocal),
    tool("play_track", "play", "Play a track by the ID returned in get_library.", &[("id", Text, true)], Local),
    tool("pause_playback", "pause", "Pause playback.", &[], Local),
    tool("resume_playback", "resume", "Resume paused playback.", &[], Local),
    tool("stop_playback", "stop", "Stop playback.", &[], Local),
    tool("next_track", "next", "Play the next track in library order.", &[], Local),
    tool("previous_track", "previous", "Play the previous track in library order.", &[], Local),
    tool("seek_playback", "seek", "Move within the current track, keeping its play or pause state.", &[("position_secs", Argument::Seconds, true)], Local),
    tool("get_listening_history", "listening_history", "Read this device's total listened milliseconds and recent sessions with their track metadata. Newest first, default page size 50.", &[
        ("offset", Integer { min: 0, max: u32::MAX as u64 }, false),
        ("limit", Integer { min: 1, max: 200 }, false),
    ], ReadLocal),
    tool("get_library", "library", "Read cached tracks with source audio metadata. Search titles, artists and albums (case-insensitive) and page the matches. Default page size is 50.", &[
        ("query", Text, false),
        ("offset", Integer { min: 0, max: u32::MAX as u64 }, false),
        ("limit", Integer { min: 1, max: 200 }, false),
    ], ReadLocal),
    tool("get_library_revision", "revision", "Read the current library revision in this FEOMS process.", &[], ReadLocal),
    tool("set_local_folder", "set_folder", "Choose and scan an absolute path to a local music folder (desktop only).", &[("path", Text, true)], Local),
    tool("refresh_library", "refresh", "Rescan the active library on the device.", &[], Local),
    tool("get_drive_status", "drive_status", "Read Google Drive connection, folders and sync status.", &[], ReadLocal),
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
        let mut command = if self.command == "library" {
            Map::new()
        } else {
            arguments.clone()
        };
        if self.command == "drive_folders" {
            command.entry("parent").or_insert(json!("root"));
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
                    let value = tool_result(tool.command, value, &arguments);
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

fn search_text(input: &str) -> String {
    icu_normalizer::ComposingNormalizer::new_nfc()
        .normalize(input)
        .to_lowercase()
        .replace('ё', "е")
}

fn tool_result(op: &str, mut value: Value, arguments: &Map<String, Value>) -> Value {
    match op {
        "library" => {
            let query = search_text(arguments.get("query").and_then(Value::as_str).unwrap_or(""));
            let terms: Vec<_> = query.split_whitespace().collect();
            let offset = arguments.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let limit = arguments.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
            if let Some(tracks) = value.get_mut("tracks").and_then(Value::as_array_mut) {
                let mut matches = std::mem::take(tracks);
                if !terms.is_empty() {
                    matches.retain(|track| {
                        let fields = ["title", "artist", "album"]
                            .iter()
                            .filter_map(|field| track[field].as_str())
                            .collect::<Vec<_>>()
                            .join(" ");
                        let text = search_text(&fields);
                        terms.iter().all(|term| text.contains(term))
                    });
                }
                let count = matches.len();
                tracks.extend(matches.into_iter().skip(offset).take(limit));
                value["total"] = json!(count);
                value["next_offset"] =
                    json!((offset.saturating_add(limit) < count).then(|| offset + limit));
            }
            value
        }
        "set_folder" | "refresh" | "drive_sync" => json!({
            "folder": value["folder"],
            "drive": value["drive"],
            "skipped": value["skipped"],
            "track_count": value["tracks"].as_array().map(Vec::len)
        }),
        _ => value,
    }
}
