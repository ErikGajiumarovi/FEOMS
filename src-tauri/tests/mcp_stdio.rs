#![cfg(all(unix, not(any(target_os = "android", target_os = "ios"))))]

use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

#[test]
fn march_stdio_accepts_initialized_notification_in_a_batch() {
    let empty_profile = tempfile::tempdir().unwrap();
    let replies = stdio(
        empty_profile.path(),
        [
            initialize("2025-03-26"),
            json!([initialized()]),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_playback_state"}}),
        ],
    );
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(replies[1]["result"]["isError"], true);
    // The bridge reached discovery after initialization, and the selected profile has no app.
    assert_eq!(
        replies[1]["result"]["content"][0]["text"],
        "Open FEOMS on this device to run this command."
    );
}

#[test]
fn stdio_advertises_every_tool_and_resource_with_the_app_closed() {
    let profile = tempfile::tempdir().unwrap();
    for version in ["2025-11-25", "2025-06-18", "2024-11-05"] {
        let replies = stdio(
            profile.path(),
            [
                initialize(version),
                initialized(),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
                json!({"jsonrpc":"2.0","id":3,"method":"resources/list"}),
            ],
        );
        assert_eq!(replies.len(), 3);
        assert_eq!(replies[0]["result"]["protocolVersion"], version);
        let tools = replies[1]["result"]["tools"].as_array().unwrap();
        let mut names: Vec<_> = tools
            .iter()
            .map(|tool| {
                assert_eq!(tool.get("annotations").is_some(), version != "2024-11-05");
                tool["name"].as_str().unwrap()
            })
            .collect();
        names.sort_unstable();
        let mut expected: Vec<_> = "
            add_to_playlist check_drive_changes
            clear_queue connect_google_drive create_playlist
            delete_history_entry delete_playlist disconnect_google_drive enqueue_tracks
            ensure_feoms_drive_folder export_playlist_m3u get_album_tracks get_audio_settings get_drive_downloads
            get_drive_status get_favorites get_library get_library_revision get_listening_history
            get_listening_stats get_playback_state get_playlist get_queue get_smart_playlist
            get_storage_info get_track_artwork get_track_lyrics import_playlist_m3u is_mobile
            list_albums list_artists list_drive_folders list_genres list_playlists
            move_queue_item next_track pause_playback play_context play_context_index
            play_library_query play_playlist play_queue_item play_track
            previous_track remove_from_playlist remove_from_queue reorder_playlist
            resume_last_playback resume_playback seek_playback set_album_track set_equalizer set_favorite
            set_muted set_repeat_mode set_replay_gain set_shuffle
            set_volume stop_playback sync_drive toggle_favorite update_playlist
            upload_tracks_to_drive backup_personal_data get_personal_sync_status preview_personal_sync
            enable_personal_sync use_local_personal_profile sync_personal_data recover_personal_data
            list_personal_resume_devices resume_from_personal_device
        ".split_whitespace().collect();
        expected.sort_unstable();
        assert_eq!(names, expected);
        let schema = |name| &tools.iter().find(|tool| tool["name"] == name).unwrap()["inputSchema"];
        assert_eq!(
            schema("play_track")["properties"]["expected_source_key"]["type"],
            "string"
        );
        assert_eq!(schema("play_queue_item")["required"], json!(["item_id"]));
        assert_eq!(schema("play_context_index")["required"], json!(["index"]));
        assert!(schema("import_playlist_m3u")["properties"]
            .get("base_dir")
            .is_none());

        let mut uris: Vec<_> = replies[2]["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|resource| resource["uri"].as_str().unwrap())
            .collect();
        uris.sort_unstable();
        assert_eq!(
            uris,
            [
                "feoms://audio-settings",
                "feoms://drive/status",
                "feoms://favorites",
                "feoms://library",
                "feoms://personal-sync",
                "feoms://playlists",
                "feoms://queue",
                "feoms://state",
                "feoms://stats",
                "feoms://storage",
            ]
        );
    }
}

#[test]
fn stdio_dispatches_a_playlist_mutation_to_the_application_service() {
    use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};
    use feoms_lib::application::{ports::Audio, Command, Reply, Service};
    use feoms_lib::domain::Playback;
    use feoms_lib::DeviceDatabase;
    use std::net::TcpListener;
    use std::sync::Arc;

    struct NoAudio;

    impl Audio for NoAudio {
        fn play(&mut self, _: &str, _: &Path) -> Result<(), String> {
            unreachable!("the test only creates a playlist")
        }
        fn pause(&mut self) -> Result<(), String> {
            unreachable!()
        }
        fn resume(&mut self) -> Result<(), String> {
            unreachable!()
        }
        fn stop(&mut self) -> Result<(), String> {
            unreachable!()
        }
        fn state(&mut self) -> Playback {
            Playback::default()
        }
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(DeviceDatabase::open(dir.path()).unwrap());
    let service = Arc::new(
        Service::with_stores(
            Box::new((*db).clone()),
            Box::new(NoAudio),
            None,
            db.clone(),
            db,
        )
        .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/command", listener.local_addr().unwrap());
    let discovery = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    serde_json::to_writer(discovery.as_file(), &json!({"url":url,"token":TOKEN})).unwrap();
    discovery.persist(dir.path().join("agent.json")).unwrap();
    let router = Router::new()
        .route(
            "/command",
            post(
                |State(service): State<Arc<Service>>,
                 headers: HeaderMap,
                 Json(command): Json<Command>| async move {
                    assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
                    let reply = service.execute(command).unwrap();
                    Json(reply)
                },
            ),
        )
        .with_state(service.clone());
    let runtime = tauri::async_runtime::handle();
    let (shutdown, stopped) = tokio::sync::oneshot::channel();
    let server = runtime.spawn(async move {
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    let replies = stdio(
        dir.path(),
        [
            initialize("2025-11-25"),
            initialized(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
                "name":"create_playlist","arguments":{"name":"From stdio"}
            }}),
        ],
    );
    shutdown.send(()).unwrap();
    runtime.block_on(server).unwrap();

    assert_eq!(replies.len(), 2);
    let playlist = &replies[1]["result"]["structuredContent"];
    assert_eq!(playlist["name"], "From stdio", "{:?}", replies[1]);
    let Reply::Playlists(list) = service.execute(Command::ListPlaylists).unwrap() else {
        panic!("Expected playlist summaries");
    };
    assert_eq!(list.len(), 1);
    assert_eq!(playlist["id"], list[0].id);
}

fn initialize(version: &str) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":version,"capabilities":{},"clientInfo":{"name":"test","version":"1"}
    }})
}

fn initialized() -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/initialized"})
}

fn stdio(profile: &Path, messages: impl IntoIterator<Item = Value>) -> Vec<Value> {
    let mut helper = Command::new(env!("CARGO_BIN_EXE_feoms-mcp"))
        .env("FEOMS_DATA_DIR", profile)
        .env("FEOMS_MCP_TIMEOUT_SECS", "5")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut input = helper.stdin.take().unwrap();
        for message in messages {
            writeln!(input, "{message}").unwrap();
        }
    }
    let output = helper.wait_with_output().unwrap();
    assert!(output.status.success());
    let mut replies: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    replies.sort_by_key(|reply| reply["id"].as_u64().unwrap());
    replies
}
