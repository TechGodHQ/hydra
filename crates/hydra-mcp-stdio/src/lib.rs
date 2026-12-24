//! Hydra MCP stdio runtime: a minimal, reusable MCP server over
//! newline-delimited JSON-RPC on stdio.
//!
//! Speaks just enough of the MCP spec for tool-driven agents: `initialize`,
//! `notifications/initialized`, `ping`, `tools/list`, and `tools/call`. Tool
//! definitions come from the caller (generated `mcp.json`), and dispatch is
//! a single async closure — the project's operation implementation stays the
//! only place business logic lives.
//!
//! Invalid JSON on an input line is answered with the JSON-RPC 2.0 parse
//! error (`-32700`, `id: null`), while notifications (messages without an
//! `id`) remain unanswered.
//!
//! Extracted from iris-mcp's transport layer for reuse across hydra projects.

use std::{collections::BTreeSet, future::Future};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Constant identifying the MCP protocol version implemented here.
pub const PROTOCOL_VERSION: &str = "2024-11-05";

/// Serve MCP over stdio until stdin closes.
///
/// `tools` is the JSON array from generated `mcp.json` (`{"tools": [...]}` is
/// also accepted — the `tools` member is extracted). `dispatch` receives the
/// tool name and arguments object and returns the tool result value. Dispatch
/// errors are reported to the client as tool results with `isError: true`
/// carrying the error message, preserving the caller's `Display` text.
///
/// # Errors
///
/// Returns an error only on stdio failures; protocol-level errors are
/// reported as JSON-RPC error responses to the client.
pub async fn serve<F, Fut>(
    server_name: &str,
    server_version: &str,
    tools: Value,
    dispatch: F,
) -> Result<(), Box<dyn std::error::Error>>
where
    F: Fn(String, Value) -> Fut + Send + Sync,
    Fut: Future<Output = Result<Value, String>> + Send,
{
    let tools_value = normalize_tools(tools);
    let server_info = json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": server_name, "version": server_version },
    });

    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin);
    let mut stdout = tokio::io::stdout();
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let Some(response) = handle_line(&line, &tools_value, &server_info, &dispatch).await else {
            continue;
        };
        let mut framed = serde_json::to_string(&response)?;
        framed.push('\n');
        stdout.write_all(framed.as_bytes()).await?;
        stdout.flush().await?;
    }
    Ok(())
}

/// Decode and handle one newline-delimited input line.
///
/// Blank lines and JSON-RPC notifications (messages without an `id`) produce
/// no response. A non-empty line that is not valid JSON is answered with the
/// JSON-RPC 2.0 parse error (`-32700`, `id: null`); protocol-level handling of
/// valid requests lives in [`handle_request`].
async fn handle_line<F, Fut>(
    line: &str,
    tools: &Value,
    server_info: &Value,
    dispatch: &F,
) -> Option<Value>
where
    F: Fn(String, Value) -> Fut + Send + Sync,
    Fut: Future<Output = Result<Value, String>> + Send,
{
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(request) = serde_json::from_str::<Value>(trimmed) else {
        return Some(error_response(&Value::Null, -32700, "Parse error"));
    };
    // JSON-RPC 2.0: notifications never receive a response, even when the
    // method is unknown or the request is otherwise invalid.
    request.get("id")?;
    handle_request(&request, tools, server_info, dispatch).await
}

/// Handle one JSON-RPC request value, returning `None` when no response
/// should be sent (notifications).
async fn handle_request<F, Fut>(
    request: &Value,
    tools: &Value,
    server_info: &Value,
    dispatch: &F,
) -> Option<Value>
where
    F: Fn(String, Value) -> Fut + Send + Sync,
    Fut: Future<Output = Result<Value, String>> + Send,
{
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return Some(error_response(
            &id,
            -32600,
            "invalid request: missing method",
        ));
    };
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));

    let result = match method {
        "initialize" => server_info.clone(),
        "notifications/initialized" | "initialized" => return None,
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools }),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(error_response(
                    &id,
                    -32602,
                    "tools/call requires params.name",
                ));
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if let Some(allowed) = tool_argument_restriction(tools, name)
                && let Some(key) = arguments
                    .as_object()
                    .and_then(|arguments| arguments.keys().find(|key| !allowed.contains(*key)))
            {
                return Some(error_response(
                    &id,
                    -32602,
                    &undeclared_argument_message(name, key, &allowed),
                ));
            }
            match dispatch(name.to_string(), arguments).await {
                Ok(value) => json!({
                    "content": [{ "type": "text", "text": value.to_string() }],
                }),
                Err(message) => json!({
                    "content": [{ "type": "text", "text": message }],
                    "isError": true,
                }),
            }
        }
        other => {
            return Some(error_response(
                &id,
                -32601,
                &format!("method not found: {other}"),
            ));
        }
    };

    Some(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    }))
}

/// Normalize either a bare tools array or a `{"tools": [...]}` wrapper.
fn normalize_tools(tools: Value) -> Value {
    match tools {
        Value::Array(_) => tools,
        Value::Object(ref map) => map.get("tools").cloned().unwrap_or_else(|| json!([])),
        _ => json!([]),
    }
}

/// Declared argument names for one tool, present only when the tool's
/// `inputSchema` sets `additionalProperties: false`.
fn tool_argument_restriction(tools: &Value, name: &str) -> Option<BTreeSet<String>> {
    let tools = tools.as_array()?;
    let tool = tools
        .iter()
        .find(|tool| tool.get("name").and_then(Value::as_str) == Some(name))?;
    let schema = tool.get("inputSchema")?;
    if schema.get("additionalProperties").and_then(Value::as_bool) != Some(false) {
        return None;
    }
    Some(
        schema
            .get("properties")
            .and_then(Value::as_object)
            .map(|properties| properties.keys().cloned().collect())
            .unwrap_or_default(),
    )
}

/// Build the rejection message naming the tool, the undeclared argument and
/// the declared argument names.
fn undeclared_argument_message(tool: &str, key: &str, allowed: &BTreeSet<String>) -> String {
    if allowed.is_empty() {
        return format!("tool `{tool}` does not declare argument `{key}`; declared: (none)");
    }
    let declared = allowed
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    format!("tool `{tool}` does not declare argument `{key}`; declared: {declared}")
}

fn error_response(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

#[cfg(test)]
mod tests {
    use super::{PROTOCOL_VERSION, handle_line};
    use serde_json::{Value, json};

    fn tools() -> Value {
        json!([{
            "name": "echo",
            "description": "Echo the arguments back",
            "inputSchema": { "type": "object" }
        }])
    }

    fn server_info() -> Value {
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "fixture", "version": "1.2.3" }
        })
    }

    async fn dispatch(name: String, arguments: Value) -> Result<Value, String> {
        match name.as_str() {
            "echo" => Ok(arguments),
            "fail" => Err("dispatch failed: boom".to_string()),
            _ => Err(format!("unknown tool: {name}")),
        }
    }

    async fn respond(line: &str) -> Option<Value> {
        let tools = tools();
        let server_info = server_info();
        handle_line(line, &tools, &server_info, &dispatch).await
    }

    #[tokio::test]
    async fn initialize_returns_server_info() {
        let response = respond(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
            .await
            .expect("initialize must answer");
        assert_eq!(response["jsonrpc"], json!("2.0"));
        assert_eq!(response["id"], json!(1));
        assert_eq!(
            response["result"]["protocolVersion"],
            json!(PROTOCOL_VERSION)
        );
        assert_eq!(response["result"]["serverInfo"]["name"], json!("fixture"));
        assert_eq!(response["result"]["capabilities"]["tools"], json!({}));
    }

    #[tokio::test]
    async fn tools_list_returns_manifest() {
        let response = respond(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .await
            .expect("tools/list must answer");
        assert_eq!(response["result"]["tools"][0]["name"], json!("echo"));
    }

    #[tokio::test]
    async fn tools_call_success_wraps_dispatch_value() {
        let response = respond(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"echo","arguments":{"text":"hi"}}}"#,
        )
        .await
        .expect("tools/call must answer");
        let content = &response["result"]["content"][0];
        assert_eq!(content["type"], json!("text"));
        let text = content["text"].as_str().expect("text content");
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            json!({ "text": "hi" })
        );
        assert!(response["result"].get("isError").is_none());
    }

    #[tokio::test]
    async fn tools_call_error_reports_is_error_with_message() {
        let response = respond(
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"fail","arguments":{}}}"#,
        )
        .await
        .expect("tools/call must answer");
        assert_eq!(response["result"]["isError"], json!(true));
        assert_eq!(
            response["result"]["content"][0]["text"],
            json!("dispatch failed: boom")
        );
    }

    #[tokio::test]
    async fn unknown_method_returns_method_not_found() {
        let response = respond(r#"{"jsonrpc":"2.0","id":5,"method":"surprise"}"#)
            .await
            .expect("unknown request method must answer");
        assert_eq!(response["error"]["code"], json!(-32601));
        assert_eq!(response["id"], json!(5));
        assert!(
            response["error"]["message"]
                .as_str()
                .unwrap()
                .contains("surprise")
        );
    }

    #[tokio::test]
    async fn notification_gets_no_response() {
        assert!(
            respond(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .await
                .is_none()
        );
        // Unknown notification methods are equally unanswered.
        assert!(
            respond(r#"{"jsonrpc":"2.0","method":"surprise"}"#)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn malformed_json_returns_parse_error_with_null_id() {
        let response = respond(r#"{"jsonrpc":"2.0","id":6,"method":"tools/list""#)
            .await
            .expect("malformed JSON must answer");
        assert_eq!(response["jsonrpc"], json!("2.0"));
        assert_eq!(response["id"], Value::Null);
        assert_eq!(response["error"]["code"], json!(-32700));
        assert_eq!(response["error"]["message"], json!("Parse error"));
    }

    #[tokio::test]
    async fn ping_returns_empty_result() {
        let response = respond(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#)
            .await
            .expect("ping must answer");
        assert_eq!(response["id"], json!(7));
        assert_eq!(response["result"], json!({}));
    }

    #[tokio::test]
    async fn undeclared_arguments_are_rejected_before_dispatch() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let calls = Arc::new(AtomicUsize::new(0));
        let dispatch_calls = Arc::clone(&calls);
        let dispatch = move |_name: String, arguments: Value| {
            let calls = Arc::clone(&dispatch_calls);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(arguments)
            }
        };
        let tools = json!([{
            "name": "strict",
            "description": "fixture tool",
            "inputSchema": {
                "type": "object",
                "properties": {"limit": {"type": "integer"}},
                "additionalProperties": false
            }
        }]);
        let server_info = server_info();

        let accepted = handle_line(
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"strict","arguments":{"limit":1}}}"#,
            &tools,
            &server_info,
            &dispatch,
        )
        .await
        .expect("accepted call answers");
        assert!(accepted.get("error").is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let rejected = handle_line(
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"strict","arguments":{"limit":1,"bogus":true}}}"#,
            &tools,
            &server_info,
            &dispatch,
        )
        .await
        .expect("rejected call answers");
        assert_eq!(rejected["error"]["code"], json!(-32602));
        let message = rejected["error"]["message"].as_str().expect("message");
        assert!(message.contains("strict") && message.contains("bogus"));
        assert!(message.contains("limit"));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "rejection must not dispatch"
        );
    }
}
