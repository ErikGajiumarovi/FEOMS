#[cfg(unix)]
#[test]
fn march_stdio_accepts_initialized_notification_in_a_batch() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let empty_profile = tempfile::tempdir().unwrap();
    let mut helper = Command::new(env!("CARGO_BIN_EXE_feoms-mcp"))
        .env("FEOMS_DATA_DIR", empty_profile.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        helper.stdin.take().unwrap(),
        "{}\n{}\n{}",
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
        serde_json::json!([{"jsonrpc":"2.0","method":"notifications/initialized"}]),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_playback_state"}})
    )
    .unwrap();
    let output = helper.wait_with_output().unwrap();
    assert!(output.status.success());
    let replies: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(replies[1]["result"]["isError"], true);
    // The bridge reached discovery after initialization, and the selected profile has no app.
    assert_eq!(
        replies[1]["result"]["content"][0]["text"],
        "Open FEOMS on this device to run this command."
    );
}
