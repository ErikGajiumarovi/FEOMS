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
        service.execute(command)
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
            let reply = state.service.execute(command)?;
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

    use crate::application::ports::{Audio, Collection};
    use crate::domain::{Library, Phase, Playback};

    struct EmptyCollection;

    impl Collection for EmptyCollection {
        fn load(&self) -> Result<Library, String> {
            Ok(Library::default())
        }

        fn scan(&self, _: &Path) -> Result<Library, String> {
            unreachable!("the test only exercises playback")
        }

        fn save(&self, _: &Library) -> Result<(), String> {
            unreachable!("the test only exercises playback")
        }

        fn resolve(&self, _: &Path, _: &str) -> Result<PathBuf, String> {
            unreachable!("the test only exercises playback")
        }
    }

    #[derive(Default)]
    struct TestAudio(Playback);

    impl Audio for TestAudio {
        fn play(&mut self, id: &str, _: &Path) -> Result<(), String> {
            self.0.track_id = Some(id.to_owned());
            self.0.phase = Phase::Playing;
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
                Box::new(EmptyCollection),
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
                Box::new(EmptyCollection),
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
        use serde_json::Value;
        let library = json!({"tracks": [
            {"id":"one","title":"First","artist":"Band"},
            {"id":"two","title":"Blue Hour","artist":"Studio Session","album":"Ёлки Café"},
            {"id":"three","title":"Third","artist":"BAND","sample_rate_hz":96000}
        ]});
        let read = |cmd: Value| {
            assert_eq!(cmd, json!({"op":"library"}));
            Ok(library.clone())
        };
        let call = |arguments: Value| json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_library","arguments":arguments}});
        let response = mcp::dispatch(
            call(json!({"query":" band ","offset":1.0,"limit":1.0})),
            mcp::LATEST,
            false,
            read,
        )
        .unwrap();
        let page = &response["result"]["structuredContent"];
        assert_eq!(page["total"], 2);
        assert_eq!(page["next_offset"], Value::Null);
        assert_eq!(page["tracks"][0]["sample_rate_hz"], 96000);
        let response = mcp::dispatch(
            call(json!({"query":"studio blue елки cafe\u{301}"})),
            mcp::LATEST,
            false,
            read,
        )
        .unwrap();
        assert_eq!(
            response["result"]["structuredContent"]["tracks"][0]["id"],
            "two"
        );
        for args in [
            json!({"limit":201}),
            json!({"offset":-1}),
            json!({"unknown":false}),
        ] {
            let result =
                mcp::dispatch(call(args.clone()), mcp::LATEST, false, |_| unreachable!()).unwrap();
            assert_eq!(result["result"]["isError"], true);
            let result = mcp::dispatch(call(args), mcp::MARCH, false, |_| unreachable!()).unwrap();
            assert_eq!(result["error"]["code"], -32602);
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
