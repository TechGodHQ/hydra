//! Direct HTTP reproduction of a Claude-style connector opening against a
//! real loopback listener: legacy `initialize` with no per-request metadata,
//! then `tools/list`, then `tools/call` with an array-shaped result.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::time::Duration;

use hydra_mcp_http::{OriginPolicy, ServerConfig, router};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

async fn post(address: SocketAddr, headers: &[(&str, &str)], body: &str) -> (u16, String, Vec<u8>) {
    let mut request = format!(
        "POST / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        let _ = write!(request, "{name}: {value}\r\n");
    }
    request.push_str("\r\n");

    let response = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.write_all(body.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream
            .take((MAX_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut response)
            .await
            .unwrap();
        response
    })
    .await
    .expect("HTTP request exceeded its per-request timeout");
    assert!(
        response.len() <= MAX_RESPONSE_BYTES,
        "HTTP response exceeded the configured size limit"
    );

    let separator = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("HTTP response headers");
    let header_text = String::from_utf8(response[..separator].to_vec()).unwrap();
    let status = header_text
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (
        status,
        header_text.to_ascii_lowercase(),
        response[separator + 4..].to_vec(),
    )
}

#[tokio::test]
async fn claude_style_initialize_list_and_call_succeed_over_real_loopback() {
    let tools = json!([{
        "name": "task_list",
        "description": "Return the fixture task array.",
        "inputSchema": { "type": "object", "properties": {} }
    }]);
    let app = router(
        ServerConfig::new("fixture", "1.2.3", tools, OriginPolicy::RejectPresented),
        |name, arguments| async move {
            assert_eq!(name, "task_list");
            Ok(json!([{ "id": "task-1", "arguments": arguments }]))
        },
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, shutdown_signal) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_signal.await;
            })
            .await
            .unwrap();
    });

    // 1. initialize exactly as a legacy connector opens: no
    //    MCP-Protocol-Version header and no io.modelcontextprotocol metadata.
    let (status, headers, body) = post(
        address,
        &[],
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "claude", "version": "fixture" }
            }
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, 200);
    assert!(!headers.contains("mcp-session-id"));
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(value["result"]["capabilities"]["tools"], json!({}));
    assert_eq!(
        value["result"]["serverInfo"],
        json!({ "name": "fixture", "version": "1.2.3" })
    );

    // 2. notifications/initialized is acknowledged with an empty 202.
    let (status, _, body) = post(
        address,
        &[("MCP-Protocol-Version", "2025-11-25")],
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(),
    )
    .await;
    assert_eq!(status, 202);
    assert_eq!(body, [] as [u8; 0]);

    // 3. tools/list needs neither 2026 metadata nor Mcp-Method.
    let (status, _, body) = post(
        address,
        &[("MCP-Protocol-Version", "2025-11-25")],
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }).to_string(),
    )
    .await;
    assert_eq!(status, 200);
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["result"]["tools"][0]["name"], "task_list");
    assert!(value["result"].get("resultType").is_none());

    // 4. tools/call needs no Mcp-Name; an array result omits structuredContent
    //    because older clients reject a non-object there, while the text block
    //    still carries the value.
    let (status, _, body) = post(
        address,
        &[("MCP-Protocol-Version", "2025-11-25")],
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "task_list", "arguments": {} }
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, 200);
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert!(value["result"].get("structuredContent").is_none());
    let text: Value =
        serde_json::from_str(value["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text, json!([{ "id": "task-1", "arguments": {} }]));

    shutdown.send(()).unwrap();
    server.await.unwrap();
}
