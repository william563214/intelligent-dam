//! The real binary started with `--mcp`, driven over stdin/stdout like an AI client does

use intelligent_dam_lib::test_support::Database;
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn serves_requests_over_stdio_and_exits_when_stdin_closes() {
    let dir = tempfile::TempDir::new().unwrap();
    let db = Database::new(dir.path().join("intelligent_dam.db").to_str().unwrap()).unwrap();
    db.upsert_file("/v/海邊.mp4", 1, None).unwrap();
    std::fs::write(dir.path().join("settings.json"), r#"{"aiAccessEnabled":true}"#).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_intelligent-dam"))
        .arg("--mcp")
        .arg(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let requests = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "not json",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search_library"}}"#,
    ];
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{}", requests.join("\n")).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let replies: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 3, "notifications get no reply: {replies:?}");
    assert_eq!(replies[1]["error"]["code"], -32700);
    let text = replies[2]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("海邊.mp4"), "{text}");
}
