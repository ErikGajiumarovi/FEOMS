use std::fs::{self, DirBuilder};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{
    routing::{any, post},
    Json, Router,
};
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::sync::{oneshot, Semaphore};
use uuid::Uuid;

use super::{discovery::Discovery, mcp};
use crate::application::{Command, Service};

const BODY_TIMEOUT: Duration = Duration::from_secs(5);

pub struct AgentServer {
    discovery: PathBuf,
    shutdown: Option<oneshot::Sender<()>>,
}

impl Drop for AgentServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let _ = fs::remove_file(&self.discovery);
    }
}

struct AgentState {
    service: Arc<Service>,
    host: String,
    token: String,
    active_commands: Arc<Semaphore>,
}

/// Publish the local command endpoint in the app's per-user data directory.
/// Clients POST JSON with `Authorization: Bearer <token>` from `agent.json`.
/// Hold the returned handle for the lifetime of the app.
pub fn start(service: Arc<Service>, dir: &Path) -> Result<AgentServer, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|err| format!("Cannot bind agent API: {err}"))?;
    let host = listener
        .local_addr()
        .map_err(|err| format!("Cannot read agent API address: {err}"))?
        .to_string();
    listener
        .set_nonblocking(true)
        .map_err(|err| format!("Cannot configure agent API listener: {err}"))?;

    let runtime = tauri::async_runtime::handle();
    let listener = {
        let _guard = runtime.inner().enter();
        tokio::net::TcpListener::from_std(listener)
    }
    .map_err(|err| format!("Cannot register agent API listener: {err}"))?;

    let token = Uuid::new_v4().simple().to_string();
    let discovery = publish_discovery(
        dir,
        &Discovery {
            url: format!("http://{host}/command"),
            token: token.clone(),
            mcp_url: Some(format!("http://{host}/mcp")),
        },
    )
    .map_err(|err| format!("Cannot publish agent API discovery file: {err}"))?;

    let state = Arc::new(AgentState {
        service,
        host,
        token,
        active_commands: Arc::new(Semaphore::new(mcp::MAX_ACTIVE)),
    });
    let app = Router::new()
        .route("/command", post(execute_command))
        .route("/mcp", any(execute_mcp))
        .layer(DefaultBodyLimit::max(mcp::MAX_FRAME))
        .layer(middleware::from_fn_with_state(state.clone(), authorize))
        .with_state(state);

    let (shutdown, stopped) = oneshot::channel();
    runtime.spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await;
    });

    Ok(AgentServer {
        discovery,
        shutdown: Some(shutdown),
    })
}

fn publish_discovery(dir: &Path, connection: &Discovery) -> std::io::Result<PathBuf> {
    let mut directory = DirBuilder::new();
    directory.recursive(true);
    #[cfg(unix)]
    directory.mode(0o700);
    directory.create(dir)?;

    // NamedTempFile uses mode 0600 on Unix. Persist atomically replaces stale discovery files.
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, connection)?;
    let discovery = dir.join("agent.json");
    file.persist(&discovery).map_err(|err| err.error)?;
    Ok(discovery)
}

async fn authorize(State(state): State<Arc<AgentState>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    if headers.contains_key(header::ORIGIN) {
        return error(StatusCode::FORBIDDEN, "Browser origins are forbidden");
    }
    if !single_header(headers, header::HOST)
        .is_some_and(|host| host.as_bytes() == state.host.as_bytes())
    {
        return error(StatusCode::BAD_REQUEST, "Invalid Host header");
    }
    let credentials = single_header(headers, header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '));
    if !credentials.is_some_and(|(scheme, token)| {
        scheme.eq_ignore_ascii_case("Bearer")
            && bool::from(token.as_bytes().ct_eq(state.token.as_bytes()))
    }) {
        let mut response = error(StatusCode::UNAUTHORIZED, "Invalid bearer token");
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return response;
    }

    next.run(request).await
}

async fn execute_command(State(state): State<Arc<AgentState>>, request: Request) -> Response {
    let Ok(permit) = state.active_commands.clone().try_acquire_owned() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "Too many active commands");
    };
    let command =
        match tokio::time::timeout(BODY_TIMEOUT, Json::<Command>::from_request(request, &())).await
        {
            Ok(Ok(Json(command))) => command,
            Ok(Err(rejection)) => return error(rejection.status(), "Invalid command body"),
            Err(_) => return error(StatusCode::REQUEST_TIMEOUT, "Command body timed out"),
        };

    let service = Arc::clone(&state.service);
    match tauri::async_runtime::spawn_blocking(move || {
        let _permit = permit;
        service.execute_agent(command)
    })
    .await
    {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(message)) => error(StatusCode::BAD_REQUEST, &message),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "Command task failed"),
    }
}

async fn execute_mcp(State(state): State<Arc<AgentState>>, request: Request) -> Response {
    let headers = request.headers();
    let protocol_header = HeaderName::from_static("mcp-protocol-version");
    let version = if headers.contains_key(&protocol_header) {
        match single_header(headers, protocol_header).and_then(|value| value.to_str().ok()) {
            Some(version) if mcp::supports(version, false) => version.to_owned(),
            _ => return error(StatusCode::BAD_REQUEST, "Unsupported MCP protocol version"),
        }
    } else {
        mcp::MARCH.to_owned()
    };
    if request.method() != axum::http::Method::POST {
        return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response();
    }
    if !mcp::ACCEPT.split(", ").all(|media| accepts(headers, media)) {
        return error(
            StatusCode::NOT_ACCEPTABLE,
            "Accept must include application/json and text/event-stream",
        );
    }
    if !single_header(headers, header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
        );
    }
    let Ok(permit) = state.active_commands.clone().try_acquire_owned() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "Too many active commands");
    };
    let body = match tokio::time::timeout(BODY_TIMEOUT, Bytes::from_request(request, &())).await {
        Ok(Ok(body)) => body,
        Ok(Err(rejection)) => return error(rejection.status(), "Invalid MCP body"),
        Err(_) => return error(StatusCode::REQUEST_TIMEOUT, "MCP body timed out"),
    };
    let message = match mcp::parse(&body) {
        Ok(message) => message,
        Err(error) => return Json(error).into_response(),
    };
    match tauri::async_runtime::spawn_blocking(move || {
        let _permit = permit;
        mcp::dispatch(message, &version, false, |value| {
            let command: Command = serde_json::from_value(value).map_err(|err| err.to_string())?;
            if cfg!(mobile) && matches!(command, Command::DriveUpload { .. }) {
                return Err("Uploading local files is available in FEOMS for desktop.".into());
            }
            let reply = state.service.execute_agent(command)?;
            serde_json::to_value(reply).map_err(|err| err.to_string())
        })
    })
    .await
    {
        Ok(Some(response)) => Json(response).into_response(),
        Ok(None) => StatusCode::ACCEPTED.into_response(),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "MCP command task failed"),
    }
}

fn accepts(headers: &HeaderMap, media_type: &str) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|range| {
            let mut parts = range.split(';');
            parts
                .next()
                .is_some_and(|media| media.trim().eq_ignore_ascii_case(media_type))
                && parts.all(|part| {
                    let Some((key, value)) = part.trim().split_once('=') else {
                        return true;
                    };
                    !key.trim().eq_ignore_ascii_case("q")
                        || value
                            .trim()
                            .parse::<f64>()
                            .is_ok_and(|q| q > 0.0 && q <= 1.0)
                })
        })
}

fn single_header(headers: &HeaderMap, name: HeaderName) -> Option<&HeaderValue> {
    let mut values = headers.get_all(name).into_iter();
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Instant;

    use crate::application::listening::ListeningStore;
    use crate::application::ports::{Audio, Collection, MediaInspector};
    use crate::domain::{Library, Phase, Playback, StorageInfo, Track, TrackLyrics};
    use crate::DeviceDatabase;
    use serde_json::Value;

    #[derive(Default)]
    struct TestCollection(Library);

    impl Collection for TestCollection {
        fn load(&self) -> Result<Library, String> {
            Ok(self.0.clone())
        }

        fn scan(&self, _: &Path) -> Result<Library, String> {
            unreachable!("the test only exercises playback")
        }

        fn save(&self, _: &Library) -> Result<(), String> {
            unreachable!("the test only exercises playback")
        }

        fn resolve(&self, folder: &Path, id: &str) -> Result<PathBuf, String> {
            Ok(folder.join(id))
        }
    }

    #[derive(Default)]
    struct TestAudio(Playback);

    impl Audio for TestAudio {
        fn play(&mut self, id: &str, _: &Path) -> Result<(), String> {
            self.0 = Playback {
                track_id: Some(id.to_owned()),
                phase: Phase::Playing,
                ..Playback::default()
            };
            Ok(())
        }

        fn pause(&mut self) -> Result<(), String> {
            self.0.phase = Phase::Paused;
            Ok(())
        }

        fn resume(&mut self) -> Result<(), String> {
            self.0.phase = Phase::Playing;
            Ok(())
        }

        fn stop(&mut self) -> Result<(), String> {
            self.0 = Playback::default();
            Ok(())
        }

        fn seek(&mut self, seconds: f64) -> Result<(), String> {
            self.0.position_secs = seconds;
            Ok(())
        }

        fn state(&mut self) -> Playback {
            self.0.clone()
        }
    }

    #[test]
    fn authenticated_commands_share_state_and_discovery_is_cleaned_up() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("feoms");
        let service = Arc::new(
            Service::new(
                Box::new(TestCollection::default()),
                Box::new(TestAudio::default()),
                None,
            )
            .unwrap(),
        );
        service.execute(Command::Resume).unwrap();
        let server = start(Arc::clone(&service), &dir).unwrap();

        let path = dir.join("agent.json");
        let discovery: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let host = discovery["url"]
            .as_str()
            .unwrap()
            .strip_prefix("http://")
            .unwrap()
            .strip_suffix("/command")
            .unwrap();
        assert!(host.starts_with("127.0.0.1:"));
        let token = discovery["token"].as_str().unwrap();
        let auth = format!("Authorization: Bearer {token}\r\n");
        let pause = r#"{"op":"pause"}"#;
        let origin = format!("{auth}Origin: null\r\n");
        for (request_host, headers, expected) in [
            (host, "", 401),
            (host, "Authorization: Bearer wrong\r\n", 401),
            (host, origin.as_str(), 403),
            ("example.com", auth.as_str(), 400),
        ] {
            let (status, _) = post_command(host, request_host, headers, pause);
            assert_eq!(status, expected);
        }
        assert_eq!(
            json!(service.execute(Command::State).unwrap())["phase"],
            "playing"
        );

        assert_eq!(post_command(host, host, &auth, "{").0, 400);
        assert_eq!(
            post_command(host, host, &auth, &" ".repeat(mcp::MAX_FRAME + 1)).0,
            413
        );
        assert_eq!(post_command(host, host, &auth, pause).0, 200);
        assert_eq!(
            json!(service.execute(Command::State).unwrap())["phase"],
            "paused"
        );

        service.execute(Command::Resume).unwrap();
        let (status, state) = post_command(host, host, &auth, r#"{"op":"state"}"#);
        assert_eq!(status, 200);
        assert_eq!(state["phase"], "playing");

        drop(server);
        assert!(!path.exists());
        let deadline = Instant::now() + Duration::from_secs(3);
        while TcpStream::connect(host).is_ok() {
            assert!(
                Instant::now() < deadline,
                "agent listener did not shut down"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn mcp_playback_and_legacy_commands_share_the_application_service() {
        let dir = tempfile::tempdir().unwrap();
        let service = Arc::new(
            Service::new(
                Box::new(TestCollection::default()),
                Box::new(TestAudio::default()),
                None,
            )
            .unwrap(),
        );
        let _server = start(service.clone(), dir.path()).unwrap();
        let connection = super::super::discovery::read(dir.path()).unwrap();
        let host = connection
            .mcp_url
            .as_deref()
            .unwrap()
            .strip_prefix("http://")
            .unwrap()
            .strip_suffix("/mcp")
            .unwrap();
        let auth = format!("Authorization: Bearer {}\r\n", connection.token);
        let headers = format!("{auth}Accept: {}\r\n", mcp::ACCEPT);
        let rpc = |extra: &str, body: serde_json::Value| {
            request(
                host,
                host,
                "POST /mcp",
                &format!("{headers}{extra}"),
                &body.to_string(),
            )
        };
        let modern = "MCP-Protocol-Version: 2025-11-25\r\n";
        let pause = json!({"jsonrpc":"2.0","id":"p","method":"tools/call","params":{"name":"pause_playback"}});
        for (method, request_host, extra, status) in [
            ("GET /mcp", host, "", 401),
            ("DELETE /mcp", host, auth.as_str(), 405),
            ("POST /mcp", "example.org", auth.as_str(), 400),
            (
                "POST /mcp",
                host,
                format!("{auth}Origin: null\r\n").as_str(),
                403,
            ),
            ("POST /mcp", host, auth.as_str(), 406),
        ] {
            assert_eq!(request(host, request_host, method, extra, "{}").0, status);
        }

        let init = rpc(
            "",
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
        );
        assert_eq!(init.1["result"]["protocolVersion"], mcp::LATEST);
        assert_eq!(
            rpc(
                modern,
                json!({"jsonrpc":"2.0","method":"notifications/initialized"})
            ),
            (202, serde_json::Value::Null)
        );
        assert_eq!(
            request(host, host, "POST /mcp", &headers, "{").1["error"]["code"],
            -32700
        );
        assert_eq!(
            rpc(modern, json!([pause.clone()])).1["error"]["code"],
            -32600
        );
        let paused = rpc(modern, pause.clone());
        assert_eq!(paused.0, 200);
        assert_eq!(paused.1["id"], "p");
        assert_eq!(paused.1["result"]["structuredContent"]["phase"], "paused");

        assert_eq!(post_command(host, host, &auth, r#"{"op":"resume"}"#).0, 200);
        let read = json!({"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":"feoms://state"}});
        let state = rpc(modern, read.clone()).1;
        let content = &state["result"]["contents"][0];
        assert_eq!(content["uri"], "feoms://state");
        let body: serde_json::Value =
            serde_json::from_str(content["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["phase"], "playing");

        let tool = |name, arguments| {
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}})
        };
        let volume = rpc(modern, tool("set_volume", json!({"volume":0.45})));
        assert_eq!(volume.0, 200);
        assert_eq!(volume.1["result"]["structuredContent"]["volume"], 0.45);
        assert_eq!(
            json!(service.execute(Command::State).unwrap())["volume"],
            0.45
        );
        service.execute(Command::SetMuted { muted: true }).unwrap();
        let state = rpc(modern, tool("get_playback_state", json!({}))).1;
        assert_eq!(state["result"]["structuredContent"]["volume"], 0.45);
        assert_eq!(state["result"]["structuredContent"]["muted"], true);
        let unmuted = rpc(modern, tool("set_muted", json!({"muted":false}))).1;
        assert_eq!(unmuted["result"]["structuredContent"]["muted"], false);
        assert_eq!(
            json!(service.execute(Command::State).unwrap())["muted"],
            false
        );

        for (name, args) in [
            ("set_volume", json!({"volume": -1})),
            ("set_volume", json!({"volume": "1"})),
            ("set_volume", json!({})),
            ("set_muted", json!({"muted": "true"})),
            ("set_muted", json!({"muted": 1})),
        ] {
            assert_eq!(rpc(modern, tool(name, args)).1["result"]["isError"], true);
        }

        let batch = rpc(
            "",
            json!([read, {"jsonrpc":"2.0","method":"notifications/cancelled"}, pause]),
        )
        .1;
        assert_eq!(batch.as_array().unwrap().len(), 2);
        assert_eq!(batch[0]["id"], 2);
        assert!(batch[1]["result"].get("structuredContent").is_none());
    }

    #[test]
    fn mcp_library_filters_before_paging_and_rejects_bad_calls() {
        let app = McpFixture::new();
        let args = json!({"query":" band ","offset":1.0,"limit":1.0});
        let page = app.tool("get_library", args.clone());
        assert_eq!(page["total"], 2);
        assert_eq!(page["offset"], 1);
        assert_eq!(page["limit"], 1);
        assert_eq!(page["next_offset"], Value::Null);
        assert_eq!(page["tracks"][0]["sample_rate_hz"], 96000);
        assert_eq!(
            app.command(
                "library_query",
                json!({"query":" band ","offset":1,"limit":1})
            ),
            page
        );
        let locate = json!({"query":"band","offset":0,"limit":1,"around_track_id":THIRD});
        assert_eq!(app.tool("get_library", locate.clone()), page);
        assert_eq!(app.command("library_query", locate), page);
        let excluded = app.tool(
            "get_library",
            json!({"query":"band","offset":0,"limit":1,"around_track_id":SECOND}),
        );
        assert_eq!(excluded["offset"], 0);
        assert_ne!(excluded["tracks"][0]["id"], SECOND);
        for version in [mcp::LATEST, "2025-06-18", mcp::MARCH] {
            let response = app.rpc(version, tool_call("get_library", args.clone()));
            let content: Value =
                serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(content, page);
            assert_eq!(
                response["result"].get("structuredContent").is_some(),
                version != mcp::MARCH
            );
        }
        assert_eq!(
            app.tool(
                "get_library",
                json!({"query":"studio blue елки cafe\u{301}"})
            )["tracks"][0]["id"],
            SECOND
        );
        app.command("set_favorite", json!({"track_id":THIRD,"favorite":true}));
        let filtered = app.tool(
            "get_library",
            json!({
                "artist":"band","genre":"electronic","codec":"FLAC","lossless_only":true,
                "hi_res_only":true,"favorites_only":true,"sort_by":"quality","sort_dir":"desc"
            }),
        );
        assert_eq!(filtered["total"], 1);
        assert_eq!(filtered["tracks"][0]["id"], THIRD);
        assert_eq!(
            app.tool("get_library", json!({"album":"ёлки café","limit":1}))["tracks"][0]["id"],
            SECOND
        );
        assert_eq!(
            app.tool(
                "get_library",
                json!({"sort_by":"duration","sort_dir":"desc","limit":1})
            )["next_offset"],
            1
        );
        let full = app.resource("feoms://library", "library");
        assert_eq!(full["tracks"].as_array().unwrap().len(), 3);
        assert!(full.get("next_offset").is_none());

        for args in [
            json!({"limit":201}),
            json!({"offset":-1}),
            json!({"unknown":false}),
            json!({"hi_res_only":"true"}),
            json!({"sort_dir":"backwards"}),
        ] {
            let result = app.rpc(mcp::LATEST, tool_call("get_library", args.clone()));
            assert_eq!(result["result"]["isError"], true);
            let result = app.rpc(mcp::MARCH, tool_call("get_library", args));
            assert_eq!(result["error"]["code"], -32602);
        }
    }

    const FIRST: &str = "one.mp3";
    const SECOND: &str = "two.mp3";
    const THIRD: &str = "three.flac";

    struct TestMedia;

    impl MediaInspector for TestMedia {
        fn extract_artwork(&self, _: &Path) -> Result<Option<(String, Vec<u8>)>, String> {
            Ok(Some(("image/png".into(), vec![1, 2, 3, 4])))
        }

        fn extract_lyrics(&self, _: &Path, _: &Path) -> Result<Option<TrackLyrics>, String> {
            Ok(Some(TrackLyrics {
                track_id: String::new(),
                synced: false,
                lines: vec![],
                plain: "Test lyrics".into(),
                source: "embedded".into(),
            }))
        }

        fn storage_info(&self, library: &Library) -> Result<StorageInfo, String> {
            Ok(StorageInfo {
                track_count: library.tracks.len(),
                ..StorageInfo::default()
            })
        }
    }

    struct McpFixture {
        service: Arc<Service>,
        db: DeviceDatabase,
        host: String,
        headers: String,
        _server: AgentServer,
        _dir: tempfile::TempDir,
    }

    impl McpFixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let db = DeviceDatabase::open(dir.path()).unwrap();
            for id in [FIRST, SECOND, THIRD] {
                std::fs::write(dir.path().join(id), b"cached media").unwrap();
            }
            let track = Track {
                codec: "mp3".into(),
                duration_secs: Some(60.0),
                ..Track::default()
            };
            let library = Library {
                folder: Some(dir.path().into()),
                tracks: vec![
                    Track {
                        id: FIRST.into(),
                        title: "First".into(),
                        artist: Some("Band".into()),
                        ..track.clone()
                    },
                    Track {
                        id: SECOND.into(),
                        title: "Blue Hour".into(),
                        artist: Some("Studio Session".into()),
                        album: Some("Ёлки Café".into()),
                        ..track.clone()
                    },
                    Track {
                        id: THIRD.into(),
                        title: "Third".into(),
                        artist: Some("BAND".into()),
                        genre: Some("Electronic".into()),
                        codec: "flac".into(),
                        sample_rate_hz: Some(96_000),
                        duration_secs: Some(90.0),
                        has_artwork: true,
                        has_lyrics: true,
                        ..track
                    },
                ],
                ..Library::default()
            };
            let service = Arc::new(
                Service::with_stores(
                    Box::new(TestCollection(library)),
                    Box::new(TestAudio::default()),
                    None,
                    Arc::new(db.clone()),
                    Arc::new(db.clone()),
                )
                .unwrap()
                .with_media_inspector(Arc::new(TestMedia))
                .with_personal_sync(Arc::new(db.clone())),
            );
            let server = start(service.clone(), dir.path()).unwrap();
            let connection = super::super::discovery::read(dir.path()).unwrap();
            let host = connection
                .mcp_url
                .unwrap()
                .strip_prefix("http://")
                .unwrap()
                .strip_suffix("/mcp")
                .unwrap()
                .to_owned();
            let headers = format!(
                "Authorization: Bearer {}\r\nAccept: {}\r\n",
                connection.token,
                mcp::ACCEPT
            );
            Self {
                service,
                db,
                host,
                headers,
                _server: server,
                _dir: dir,
            }
        }

        fn command(&self, op: &str, mut args: Value) -> Value {
            args["op"] = json!(op);
            let command = serde_json::from_value(args).unwrap();
            json!(self.service.execute(command).unwrap())
        }

        fn rpc(&self, version: &str, body: Value) -> Value {
            let (status, value) = request(
                &self.host,
                &self.host,
                "POST /mcp",
                &format!("{}MCP-Protocol-Version: {version}\r\n", self.headers),
                &body.to_string(),
            );
            assert_eq!(status, 200, "{body}: {value}");
            value
        }

        fn tool(&self, name: &str, args: Value) -> Value {
            let response = self.rpc(mcp::LATEST, tool_call(name, args));
            assert!(response.get("error").is_none(), "{name}: {response}");
            assert_ne!(response["result"]["isError"], true, "{name}: {response}");
            response["result"]["structuredContent"].clone()
        }

        fn resource(&self, uri: &str, op: &str) -> Value {
            let response = self.rpc(
                mcp::LATEST,
                json!({
                    "jsonrpc":"2.0","id":1,"method":"resources/read","params":{"uri":uri}
                }),
            );
            let content = &response["result"]["contents"][0];
            assert_eq!(content["uri"], uri);
            assert_eq!(content["mimeType"], "application/json");
            let value: Value = serde_json::from_str(content["text"].as_str().unwrap()).unwrap();
            assert_eq!(value, self.command(op, json!({})), "{uri}");
            value
        }
    }

    fn tool_call(name: &str, arguments: Value) -> Value {
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}})
    }

    #[test]
    fn mcp_queue_and_playlists_share_the_live_player() {
        let app = McpFixture::new();
        app.command("play", json!({"id":THIRD}));
        let paused = app.command("pause", json!({}));
        assert_eq!(paused["phase"], "paused");
        assert_eq!(paused["can_next"], false);
        app.tool("enqueue_tracks", json!({"track_ids":[FIRST, SECOND]}));
        let state = app.command("state", json!({}));
        assert_eq!(state["phase"], "paused");
        assert_eq!(state["can_next"], true);
        let moved = app.command("queue_move", json!({"from":1,"to":0}));
        assert_eq!(moved["up_next"][0]["track_id"], SECOND);
        assert_eq!(moved["up_next"][1]["track_id"], FIRST);
        assert_eq!(app.tool("get_queue", json!({})), moved);
        assert_eq!(app.resource("feoms://queue", "get_queue"), moved);
        let second_id = &moved["up_next"][0]["item_id"];
        let first_id = &moved["up_next"][1]["item_id"];
        let relative = app.tool(
            "move_queue_item",
            json!({
                "item_id":first_id,"delta":-1,"expected_revision":moved["revision"]
            }),
        );
        assert_eq!(relative["up_next"][0]["track_id"], FIRST);
        let stale = app.rpc(
            mcp::LATEST,
            tool_call(
                "move_queue_item",
                json!({
                    "item_id":first_id,"delta":1,"expected_revision":moved["revision"]
                }),
            ),
        );
        assert_eq!(stale["result"]["isError"], true);
        assert!(stale["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Stale queue revision"));
        assert_eq!(
            app.tool("remove_from_queue", json!({"item_id":second_id}))["up_next"][0]["track_id"],
            FIRST
        );
        assert_eq!(app.tool("clear_queue", json!({}))["up_next"], json!([]));

        let playlist = app.tool(
            "create_playlist",
            json!({"name":"Offline mix","description":"Test"}),
        );
        let id = &playlist["id"];
        let added = app.tool(
            "add_to_playlist",
            json!({"playlist_id":id,"track_ids":[FIRST,THIRD]}),
        );
        let relative = app.tool(
            "reorder_playlist",
            json!({"playlist_id":id,"item_id":added["items"][0]["item_id"],"delta":1}),
        );
        assert_eq!(relative["items"][0]["track_id"], THIRD);
        app.tool(
            "reorder_playlist",
            json!({"playlist_id":id,"from":0.0,"to":0}),
        );
        let ordered = app.command("get_playlist", json!({"id":id}));
        assert_eq!(ordered["items"][0]["track_id"], THIRD);
        assert_eq!(ordered, app.tool("get_playlist", json!({"id":id})));
        let export = app.tool("export_playlist_m3u", json!({"playlist_id":id}));
        assert!(export["content"].as_str().unwrap().starts_with("#EXTM3U"));
        assert_eq!(export["track_count"], 2);
        let report = app.tool(
            "import_playlist_m3u",
            json!({"name":"Imported","content":export["content"]}),
        );
        assert_eq!(report["matched"], 2);
        assert_eq!(report["unmatched"], 0);
        let imported = &report["playlist_id"];
        let summaries = app.resource("feoms://playlists", "list_playlists");
        assert_eq!(summaries, app.tool("list_playlists", json!({}))["value"]);
        assert_eq!(summaries.as_array().unwrap().len(), 2);
        let imported_playlist = app.tool("get_playlist", json!({"id":imported}));
        app.tool(
            "play_playlist",
            json!({
                "playlist_id":imported,"start_item_id":imported_playlist["items"][0]["item_id"]
            }),
        );
        let state = app.command("state", json!({}));
        assert_eq!(state["track_id"], THIRD);
        assert_eq!(state["phase"], "playing");
        assert_eq!(state["context_name"], "Imported");
        let queue = app.command("queue_add", json!({"track_ids":[SECOND],"position":"next"}));
        let played = app.tool(
            "play_queue_item",
            json!({"item_id":queue["up_next"][0]["item_id"],"expected_revision":queue["revision"]}),
        );
        assert_eq!(played["track_id"], SECOND);
        assert_eq!(played, app.command("state", json!({})));
        assert_eq!(app.command("next", json!({}))["track_id"], FIRST);
        let queue = app.tool("get_queue", json!({}));
        assert_eq!(queue["up_next"], json!([]));
        let jumped = app.tool(
            "play_context_index",
            json!({"index":0,"expected_revision":queue["revision"]}),
        );
        assert_eq!(jumped["track_id"], THIRD);
        assert_eq!(jumped, app.command("state", json!({})));
        app.command("pause", json!({}));
        assert_eq!(app.tool("get_playback_state", json!({}))["phase"], "paused");
        let renamed = app.tool("update_playlist", json!({"id":id,"name":"Renamed"}));
        assert_eq!(renamed["name"], "Renamed");
        let reduced = app.tool(
            "remove_from_playlist",
            json!({"playlist_id":id,"item_id":ordered["items"][1]["item_id"]}),
        );
        assert_eq!(reduced["items"].as_array().unwrap().len(), 1);
        app.tool("delete_playlist", json!({"id":id}));
        assert_eq!(
            app.tool("list_playlists", json!({}))["value"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn mcp_audio_and_library_extras_share_state_with_ui_commands() {
        let app = McpFixture::new();
        app.tool(
            "play_context",
            json!({"kind":"custom","name":"Set","track_ids":[FIRST,THIRD],"start_track_id":THIRD}),
        );
        assert_eq!(app.command("state", json!({}))["context_name"], "Set");
        app.command("seek", json!({"position_secs":5.0}));
        app.command("pause", json!({}));
        app.command("stop", json!({}));
        assert_eq!(
            app.tool("resume_last_playback", json!({}))["position_secs"],
            5.0
        );

        app.tool("set_repeat_mode", json!({"mode":"all"}));
        app.tool("set_shuffle", json!({"enabled":true}));
        app.tool("set_replay_gain", json!({"mode":"album"}));
        let bands = json!([-12, -6, -3, 0, 0, 0, 1.5, 3, 6, 12]);
        app.tool(
            "set_equalizer",
            json!({"enabled":true,"preset":"custom","bands":bands}),
        );
        let settings = app.resource("feoms://audio-settings", "get_audio_settings");
        assert_eq!(app.tool("get_audio_settings", json!({})), settings);
        assert_eq!(settings["repeat_mode"], "all");
        assert_eq!(settings["shuffle"], true);
        assert_eq!(settings["replay_gain"], "album");
        assert_eq!(settings["equalizer"]["preset"], "custom");
        assert_eq!(
            settings["equalizer"]["bands"],
            json!([-12.0, -6.0, -3.0, 0.0, 0.0, 0.0, 1.5, 3.0, 6.0, 12.0])
        );
        app.command("set_shuffle", json!({"enabled":false}));
        assert_eq!(app.tool("get_audio_settings", json!({}))["shuffle"], false);

        assert_eq!(
            app.tool("set_favorite", json!({"track_id":THIRD,"favorite":true}))["value"],
            true
        );
        assert_eq!(app.command("state", json!({}))["is_favorite"], true);
        let favorites = app.resource("feoms://favorites", "get_favorites");
        assert_eq!(app.tool("get_favorites", json!({}))["value"], favorites);
        assert_eq!(favorites[0]["id"], THIRD);
        assert_eq!(
            app.tool("get_smart_playlist", json!({"kind":"favorites"}))["value"],
            favorites
        );
        let albums = app.tool("list_albums", json!({}));
        let personal = &albums["value"][0];
        assert_eq!(personal["title"], "Избранное");
        assert_eq!(personal["track_count"], 1);
        assert_eq!(albums["value"][1]["title"], "Ёлки Café");
        let album = json!({"id":personal["key"]});
        assert_eq!(
            app.tool("get_album_tracks", album.clone())["value"],
            favorites
        );
        assert_eq!(app.command("get_album_tracks", album), favorites);
        let playing = app.tool("play_context", json!({"kind":"album","id":personal["key"]}));
        assert_eq!(playing["context_name"], "Избранное");
        assert_eq!(
            app.command("get_queue", json!({}))["context_tracks"],
            json!([THIRD])
        );
        assert_eq!(
            app.tool(
                "set_album_track",
                json!({"id":personal["key"],"track_id":THIRD,"included":false})
            )["value"],
            false
        );
        assert_eq!(app.command("state", json!({}))["is_favorite"], false);
        assert_eq!(
            app.tool("list_albums", json!({}))["value"][0]["track_count"],
            0
        );
        assert_eq!(
            app.tool("list_artists", json!({}))["value"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            app.tool("list_genres", json!({}))["value"][0]["name"],
            "Electronic"
        );

        let artwork = app.tool("get_track_artwork", json!({"id":THIRD}));
        assert_eq!(artwork["available"], true);
        assert_eq!(artwork["byte_len"], 4);
        assert!(artwork.get("data_base64").is_none());
        assert_eq!(
            app.tool("get_track_artwork", json!({"id":THIRD,"include_data":true}))["data_base64"],
            "AQIDBA=="
        );
        assert_eq!(
            app.tool("get_track_lyrics", json!({"id":THIRD}))["plain"],
            "Test lyrics"
        );
        let storage = app.resource("feoms://storage", "get_storage_info");
        assert_eq!(storage["track_count"], 3);
        assert_eq!(storage, app.tool("get_storage_info", json!({})));

        app.tool(
            "play_library_query",
            json!({
                "artist":"band","sort_dir":"desc","start_track_id":THIRD,"name":"Band tracks"
            }),
        );
        let queue = app.command("get_queue", json!({}));
        assert_eq!(queue["context_tracks"], json!([THIRD, FIRST]));
        assert_eq!(queue["next_context_index"], 1);
        assert_eq!(app.command("next", json!({}))["track_id"], FIRST);
    }

    #[test]
    fn mcp_history_filters_and_mutations_use_the_device_history() {
        use sha2::{Digest, Sha256};

        let app = McpFixture::new();
        let library = app.command("library", json!({}));
        let folder = std::path::Path::new(library["folder"].as_str().unwrap());
        let source_hash = hex::encode(Sha256::digest(folder.as_os_str().as_encoded_bytes()));
        for (id, milliseconds, track) in [
            ("first", 1000, &library["tracks"][0]),
            ("second", 2000, &library["tracks"][1]),
        ] {
            let track: Track = serde_json::from_value(track.clone()).unwrap();
            let source_key = format!("local:{source_hash}/{}", track.id);
            app.db
                .checkpoint(id, &source_key, &track, 1_700_000_000, milliseconds)
                .unwrap();
        }
        let history = app.tool(
            "get_listening_history",
            json!({"query":"ЕЛКИ cafe\u{301}","limit":1}),
        );
        assert_eq!(history["total_sessions"], 1);
        assert_eq!(history["entries"][0]["session_id"], "second");
        let stats = app.resource("feoms://stats", "listening_stats");
        assert_eq!(stats["total_ms"], 3000);
        assert_eq!(stats["total_sessions"], 2);
        assert_eq!(stats, app.tool("get_listening_stats", json!({})));
        assert!(stats.get("track_metrics").is_none());
        let metrics = json!({"include_track_metrics":true,"limit":1});
        let expanded = app.tool("get_listening_stats", metrics.clone());
        assert_eq!(expanded, app.command("listening_stats", metrics));
        assert_eq!(expanded["track_metrics"].as_object().unwrap().len(), 2);
        assert_eq!(
            expanded["track_metrics"][library["tracks"][1]["id"].as_str().unwrap()]["total_ms"],
            2000
        );
        assert_eq!(
            app.tool("get_listening_stats", json!({"days":7,"limit":1}))["period_days"],
            7
        );

        assert_eq!(
            app.tool("delete_history_entry", json!({"session_id":"second"}))["value"],
            true
        );
        assert_eq!(
            app.command("listening_history", json!({}))["total_sessions"],
            1
        );
        assert_eq!(
            app.tool("delete_history_entry", json!({"session_id":"first"}))["value"],
            true
        );
        assert_eq!(
            app.command("listening_history", json!({}))["total_sessions"],
            0
        );
    }

    #[test]
    fn personal_profile_and_history_are_shared_by_mcp_and_app_commands() {
        use crate::application::user_sync::{digest, Store};
        let app = McpFixture::new();
        let account = digest(b"personal-account");
        let track = Track {
            id: format!("tracks/{account}/{}", digest(b"song")),
            title: "Shared track".into(),
            ..Track::default()
        };
        let source = format!("drive:{}", track.id);
        let id = uuid::Uuid::new_v4().to_string();
        app.db
            .checkpoint(&id, &source, &track, 1_700_000_000, 1000)
            .unwrap();
        app.db.enable(&account, true).unwrap();
        let status = app.command("personal_sync_status", json!({}));
        assert_eq!(status, app.tool("get_personal_sync_status", json!({})));
        assert_eq!(status["account"], account);
        assert_eq!(status["pending_operations"], 1);
        assert_eq!(
            app.command("listening_history", json!({})),
            app.tool("get_listening_history", json!({}))
        );
        assert_eq!(
            app.tool("delete_history_entry", json!({"session_id":id}))["value"],
            true
        );
        assert_eq!(
            app.command("listening_history", json!({}))["total_sessions"],
            0
        );
        assert_eq!(
            app.tool("use_local_personal_profile", json!({}))["enabled"],
            false
        );
        assert_eq!(
            app.command("listening_history", json!({}))["total_sessions"],
            1
        );
    }

    #[test]
    fn advertised_mcp_schemas_validate_arguments_and_dispatch_application_commands() {
        let list = mcp::dispatch(
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            mcp::LATEST,
            false,
            |_| unreachable!(),
        )
        .unwrap();
        let mut seen = std::collections::HashSet::new();
        for tool in list["result"]["tools"].as_array().unwrap() {
            let name = tool["name"].as_str().unwrap();
            let schema = &tool["inputSchema"];
            assert!(seen.insert(name), "{name}");
            assert!(!tool["description"].as_str().unwrap().is_empty(), "{name}");
            assert_eq!(schema["type"], "object", "{name}");
            assert_eq!(schema["additionalProperties"], false, "{name}");
            let read_only = name.starts_with("get_")
                || name.starts_with("list_")
                || matches!(
                    name,
                    "is_mobile" | "export_playlist_m3u" | "preview_personal_sync"
                );
            let open_world = matches!(
                name,
                "check_drive_changes"
                    | "connect_google_drive"
                    | "disconnect_google_drive"
                    | "list_drive_folders"
                    | "ensure_feoms_drive_folder"
                    | "upload_tracks_to_drive"
                    | "sync_drive"
                    | "preview_personal_sync"
                    | "enable_personal_sync"
                    | "sync_personal_data"
                    | "backup_personal_data"
                    | "recover_personal_data"
            );
            assert_eq!(tool["annotations"]["readOnlyHint"], read_only, "{name}");
            assert_eq!(tool["annotations"]["openWorldHint"], open_world, "{name}");

            let fields = schema["properties"].as_object().unwrap();
            let required = schema["required"].as_array().unwrap();
            let valid: serde_json::Map<String, Value> = required
                .iter()
                .map(|key| {
                    let key = key.as_str().unwrap();
                    (key.to_owned(), sample_argument(&fields[key]))
                })
                .collect();
            let response =
                mcp::dispatch(tool_call(name, json!(valid)), mcp::LATEST, false, |cmd| {
                    match name {
                        "enqueue_tracks" => assert_eq!(cmd["position"], "end"),
                        "get_track_artwork" => assert_eq!(cmd["include_data"], false),
                        "get_library" => assert_eq!(cmd, json!({"op":"library_query"})),
                        _ => {}
                    }
                    let _: Command = serde_json::from_value(cmd)
                        .unwrap_or_else(|error| panic!("{name}: {error}"));
                    Ok(json!({}))
                })
                .unwrap();
            assert_eq!(
                response["result"]["isError"],
                Value::Null,
                "{name}: {response}"
            );

            let reject = |args| {
                let response = mcp::dispatch(tool_call(name, args), mcp::LATEST, false, |_| {
                    panic!("Invalid arguments reached {name}")
                })
                .unwrap();
                assert_eq!(response["result"]["isError"], true, "{name}: {response}");
            };
            let mut unknown = valid.clone();
            unknown.insert("unknown".into(), json!(false));
            reject(json!(unknown));
            for key in fields.keys() {
                let mut invalid = valid.clone();
                invalid.insert(key.clone(), Value::Null);
                reject(json!(invalid));
            }
            for key in required {
                let mut missing = valid.clone();
                missing.remove(key.as_str().unwrap());
                reject(json!(missing));
            }
        }

        for (name, args) in [
            ("set_repeat_mode", json!({"mode":"ALL"})),
            (
                "set_equalizer",
                json!({"enabled":true,"preset":"custom","bands":vec![0; 9]}),
            ),
            (
                "set_equalizer",
                json!({"enabled":true,"preset":"custom","bands":vec![12.01; 10]}),
            ),
            ("enqueue_tracks", json!({"track_ids":[]})),
            ("enqueue_tracks", json!({"track_ids":[1]})),
            ("move_queue_item", json!({"from":4294967296_u64,"to":0})),
            ("get_listening_stats", json!({"days":3651})),
            ("get_listening_stats", json!({"limit":101})),
        ] {
            let response = mcp::dispatch(tool_call(name, args), mcp::LATEST, false, |_| {
                panic!("Out-of-range argument reached {name}")
            })
            .unwrap();
            assert_eq!(response["result"]["isError"], true, "{name}: {response}");
        }
    }

    fn sample_argument(schema: &Value) -> Value {
        match schema["type"].as_str().unwrap() {
            "string" => schema["enum"]
                .get(0)
                .cloned()
                .unwrap_or_else(|| json!("sample")),
            "number" | "integer" => schema["minimum"].clone(),
            "boolean" => json!(false),
            "array" => {
                let item = sample_argument(&schema["items"]);
                json!(vec![item; schema["minItems"].as_u64().unwrap() as usize])
            }
            other => panic!("Unexpected schema type: {other}"),
        }
    }

    fn post_command(addr: &str, host: &str, headers: &str, body: &str) -> (u16, serde_json::Value) {
        request(addr, host, "POST /command", headers, body)
    }

    fn request(
        addr: &str,
        host: &str,
        method: &str,
        headers: &str,
        body: &str,
    ) -> (u16, serde_json::Value) {
        let mut socket = TcpStream::connect(addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let request = format!(
            "{method} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            body.len(),
        );
        socket.write_all(request.as_bytes()).unwrap();

        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(!headers
            .to_ascii_lowercase()
            .contains("access-control-allow-origin"));
        let status = headers
            .split_ascii_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (
            status,
            if body.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::from_str(body).unwrap()
            },
        )
    }
}
