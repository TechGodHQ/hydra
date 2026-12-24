//! HYDRA-42 acceptance: an undeclared MCP tool argument is rejected by the
//! generated schema over the real stdio runtime, before the Notes dispatch
//! runs. The write sentinel proves non-execution across the process boundary.

use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use serde_json::{Value, json};

fn spawn_notes_mcp() -> (Child, ChildStdin, BufReader<ChildStdout>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_notes-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn notes-mcp");
    let stdin = child.stdin.take().expect("notes-mcp stdin");
    let stdout = child.stdout.take().expect("notes-mcp stdout");
    (child, stdin, BufReader::new(stdout))
}

fn send(stdin: &mut ChildStdin, stdout: &mut BufReader<ChildStdout>, request: &Value) -> Value {
    let mut line = serde_json::to_string(request).expect("serialize request");
    line.push('\n');
    stdin.write_all(line.as_bytes()).expect("write request");
    stdin.flush().expect("flush request");
    let mut response = String::new();
    stdout.read_line(&mut response).expect("read response");
    serde_json::from_str(&response).expect("response is JSON")
}

fn tool_call(id: u64, name: &str, arguments: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments }
    })
}

fn stats_count(stdout_value: &Value) -> Value {
    let text = stdout_value["result"]["content"][0]["text"]
        .as_str()
        .expect("stats text content");
    let stats: Value = serde_json::from_str(text).expect("stats JSON");
    stats["count"].clone()
}

#[test]
fn undeclared_tool_argument_is_rejected_before_dispatch_over_stdio() {
    let (mut child, mut stdin, mut stdout) = spawn_notes_mcp();

    let initialize = send(
        &mut stdin,
        &mut stdout,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        }),
    );
    assert_eq!(initialize["result"]["protocolVersion"], json!("2024-11-05"));

    let list = send(
        &mut stdin,
        &mut stdout,
        &tool_call(2, "list_notes", &json!({"limit": 1})),
    );
    assert!(
        list.get("error").is_none(),
        "declared args must work: {list}"
    );

    let rejected = send(
        &mut stdin,
        &mut stdout,
        &tool_call(
            3,
            "create_note",
            &json!({"title": "stdio sentinel", "body": "must not run", "bogus": true}),
        ),
    );
    assert_eq!(rejected["error"]["code"], json!(-32602));
    let message = rejected["error"]["message"]
        .as_str()
        .expect("rejection message");
    assert!(message.contains("create_note") && message.contains("bogus"));
    assert!(message.contains("title") && message.contains("body"));

    let before = send(
        &mut stdin,
        &mut stdout,
        &tool_call(4, "note_stats", &json!({})),
    );
    assert_eq!(
        stats_count(&before),
        json!(2),
        "rejected write must not run"
    );

    let created = send(
        &mut stdin,
        &mut stdout,
        &tool_call(
            5,
            "create_note",
            &json!({"title": "stdio created", "body": "through declared args"}),
        ),
    );
    assert!(
        created.get("error").is_none(),
        "declared write must succeed: {created}"
    );

    let after = send(
        &mut stdin,
        &mut stdout,
        &tool_call(6, "note_stats", &json!({})),
    );
    assert_eq!(stats_count(&after), json!(3));

    drop(stdin);
    let status = child.wait().expect("wait for notes-mcp");
    assert!(status.success());
}
