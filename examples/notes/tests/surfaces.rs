//! The hydra claim, proven: one dispatch implementation drives CLI, HTTP,
//! and MCP with identical results and errors.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use notes_example::generated::GeneratedOperationInput;
use notes_example::{AppState, execute_operation};
use serde_json::{Value, json};
use tower::util::ServiceExt;

async fn http(state: &AppState, req: Request<Body>) -> axum::response::Response {
    notes_example::http_router(state.clone())
        .oneshot(req)
        .await
        .expect("router call")
}

async fn body_json(res: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// Call an operation the way the CLI and MCP surfaces do: through the shared
/// dispatch with a `GeneratedOperationInput`.
async fn via_dispatch(state: &AppState, op: &str, path_query_body: Value) -> Value {
    let obj = path_query_body.as_object().cloned().unwrap_or_default();
    let path = obj.get("path").and_then(|v| v.as_object()).map_or_else(
        std::collections::BTreeMap::new,
        |m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect()
        },
    );
    let query = obj.get("query").and_then(|v| v.as_object()).map_or_else(
        std::collections::BTreeMap::new,
        |m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.to_string().trim_matches('"').to_string()))
                .collect()
        },
    );
    let body = obj.get("body").cloned().unwrap_or(Value::Null);
    execute_operation(state, op, GeneratedOperationInput { path, query, body })
        .await
        .expect("dispatch succeeds")
}

#[tokio::test]
async fn all_surfaces_return_identical_results() {
    let state = AppState::with_fixtures();

    let direct = via_dispatch(&state, "get_note", json!({"path": {"note_id": "n1"}})).await;
    let expected = direct.clone();

    // HTTP surface
    let res = http(
        &state,
        Request::get("/notes/n1").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let http_value = body_json(res).await;
    assert_eq!(http_value, expected);

    // The MCP surface funnels through the same dispatch fn (see run_mcp),
    // so equality with `direct` is structural by construction; assert the
    // fixture to make a regression loud.
    assert_eq!(expected["id"], "n1");
    assert_eq!(expected["title"], "hello hydra");
}

#[tokio::test]
async fn create_then_read_roundtrip_over_http() {
    let state = AppState::with_fixtures();
    let res = http(
        &state,
        Request::post("/notes")
            .header("content-type", "application/json")
            .header("x-request-context", "test-context")
            .body(Body::from(
                serde_json::to_string(&json!({"title": "t", "body": "b"})).unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let created = body_json(res).await;
    assert_eq!(created["id"], "n3");

    let res = http(
        &state,
        Request::get(format!("/notes/{}", created["id"].as_str().unwrap()))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await, created);
}

#[tokio::test]
async fn errors_are_equivalent_across_surfaces() {
    let state = AppState::with_fixtures();

    // HTTP: typed error maps to 404
    let res = http(
        &state,
        Request::get("/notes/nope").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let body = body_json(res).await;
    assert!(body["error"].as_str().unwrap().contains("note not found"));

    // Dispatch: same operation returns the same typed error
    let err = execute_operation(
        &state,
        "get_note",
        GeneratedOperationInput {
            path: std::iter::once(("note_id".to_string(), "nope".to_string())).collect(),
            query: std::collections::BTreeMap::default(),
            body: Value::Null,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.status, StatusCode::NOT_FOUND);
    assert!(err.message.contains("note not found"));
}

#[tokio::test]
async fn cli_only_operation_is_absent_from_http() {
    let state = AppState::with_fixtures();
    let res = http(
        &state,
        Request::post("/internal/compact")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn stats_available_on_http_but_not_cli() {
    // The generator test asserts CLI absence structurally; here the HTTP
    // presence is proven live.
    let state = AppState::with_fixtures();
    let res = http(&state, Request::get("/stats").body(Body::empty()).unwrap()).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body_value = body_json(res).await;
    assert_eq!(body_value["count"], json!(2));
}

#[tokio::test]
async fn raw_request_delivers_exact_wire_bytes_and_headers() {
    // The COD-402 acceptance criterion, proven live: a raw-request
    // operation receives the exact bytes and headers as sent — including
    // a non-UTF8-safe payload that typed Json extraction would mangle or
    // reject. Header names arrive lowercased (HTTP canonical form).
    let state = AppState::with_fixtures();
    let payload: &[u8] = &[
        0x7b, 0x22, 0x61, 0x22, 0x3a, 0x31, 0x2c, 0x22, 0x62, 0x22, 0x3a, 0x32,
        0x7d, // {"a":1,"b":2}
        0xff, 0xfe, 0x00, // trailing bytes that are NOT valid UTF-8
    ];
    let res = http(
        &state,
        Request::post("/hooks/echo")
            .header("content-type", "application/json")
            .header("x-webhook-signature", "sha256=deadbeef")
            .header("x-multi", "one")
            .header("x-multi", "two")
            .body(Body::from(payload.to_vec()))
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;

    // Byte-exactness: the echoed bytes equal the wire bytes verbatim.
    assert_eq!(body["bytes_len"], json!(payload.len()));
    let echoed: Vec<u8> = body["bytes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| u8::try_from(v.as_u64().unwrap_or(u64::MAX)).unwrap_or(u8::MAX))
        .collect();
    assert_eq!(echoed, payload.to_vec());

    // Headers arrive with values intact (single-valued header).
    assert_eq!(
        body["headers"]["x-webhook-signature"],
        json!("sha256=deadbeef")
    );
    assert_eq!(body["headers"]["content-type"], json!("application/json"));
    // Multi-valued headers collapse to one entry in the BTreeMap; the last
    // value seen wins. The contract is "a header map", not multi-map.
    assert_eq!(body["headers"]["x-multi"], json!("two"));
}

#[test]
fn raw_request_route_absent_from_cli_and_mcp() {
    // echo_raw lists surfaces: [http] only — the generated CLI enum and MCP
    // schema must not mention it.
    let cli_rs = include_str!("../generated/cli.rs");
    let mcp_json = include_str!("../generated/mcp.json");
    assert!(!cli_rs.contains("echo_raw") && !cli_rs.contains("EchoRaw"));
    assert!(!mcp_json.contains("echo_raw"));
}

// ── annotate_note: json parameters + CLI representation (COD-411) ──────────

#[tokio::test]
async fn annotate_note_accepts_valid_inline_and_stored_unions_over_http() {
    let state = AppState::with_fixtures();
    let res = http(
        &state,
        Request::post("/notes/n1/annotate")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::to_string(&json!({
                    "body": "see attachment",
                    "attachments": [
                        {"mime_type": "image/png", "filename": "a.png", "data_base64": "aGk="},
                        {"stored_id": "11111111-1111-1111-1111-111111111111"}
                    ]
                }))
                .unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(
        body["attachments"],
        json!([
            {"kind": "inline", "mime_type": "image/png"},
            {"kind": "stored", "stored_id": "11111111-1111-1111-1111-111111111111"}
        ])
    );
    assert!(
        body["note"]["body"]
            .as_str()
            .unwrap()
            .contains("[annotation] see attachment")
    );
}

#[tokio::test]
async fn annotate_note_rejects_malformed_unions_with_400() {
    let state = AppState::with_fixtures();
    for bad in [
        // mixed inline + stored
        json!([{"mime_type": "image/png", "data_base64": "aGk=", "stored_id": "x"}]),
        // inline missing data_base64
        json!([{"mime_type": "image/png"}]),
        // stored with extra field
        json!([{"stored_id": "x", "filename": "y"}]),
        // unknown field
        json!([{"mime_type": "image/png", "data_base64": "aGk=", "url": "https://x"}]),
        // neither variant
        json!([{"filename": "only.png"}]),
    ] {
        let res = http(
            &state,
            Request::post("/notes/n1/annotate")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({"body": "b", "attachments": bad})).unwrap(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(
            res.status(),
            StatusCode::BAD_REQUEST,
            "union {bad} must 400"
        );
    }
}

#[tokio::test]
async fn annotate_note_without_attachments_is_text_only() {
    let state = AppState::with_fixtures();
    let res = http(
        &state,
        Request::post("/notes/n1/annotate")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::to_string(&json!({"body": "plain"})).unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(body["attachments"], json!([]));
}

#[test]
fn generated_cli_parses_repeatable_attach_flags_into_wire_shape() {
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: notes_example::generated_cli::GeneratedCommand,
    }

    let cli = Cli::try_parse_from([
        "notes",
        "annotate-note",
        "n1",
        "--body",
        "see attachments",
        "--attach",
        "/tmp/a.png",
        "--attach",
        "iris://attachment/11111111-1111-1111-1111-111111111111",
        "--attach-mime",
        "image/png",
    ])
    .expect("repeatable flags parse");
    let notes_example::generated_cli::GeneratedCommand::AnnotateNote(args) = cli.command else {
        panic!("expected annotate-note subcommand");
    };
    assert_eq!(
        args.attachments,
        Some(vec![
            "/tmp/a.png".to_string(),
            "iris://attachment/11111111-1111-1111-1111-111111111111".to_string(),
        ])
    );
    assert_eq!(args.attach_mime, Some(vec!["image/png".to_string()]));
    // parameters_json maps CLI shape back to the wire shape
    let params =
        notes_example::generated_cli::GeneratedCommand::AnnotateNote(args).parameters_json();
    assert_eq!(
        params["attachments"],
        json!([
            "/tmp/a.png",
            "iris://attachment/11111111-1111-1111-1111-111111111111"
        ])
    );
    assert_eq!(params["attach_mime"], json!(["image/png"]));
    // body + note_id flow through unchanged
    assert_eq!(params["body"], json!("see attachments"));
    assert_eq!(params["note_id"], json!("n1"));
}

#[test]
fn generated_mcp_tool_schema_carries_declared_union() {
    let mcp: Value = serde_json::from_str(include_str!("../generated/mcp.json")).unwrap();
    let tool = mcp["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == json!("annotate_note"))
        .expect("annotate_note tool present");
    let attachments = &tool["inputSchema"]["properties"]["attachments"];
    assert_eq!(attachments["type"], json!("array"));
    let one_of = attachments["items"]["oneOf"].as_array().unwrap();
    assert_eq!(one_of.len(), 2);
    assert_eq!(one_of[0]["required"], json!(["mime_type", "data_base64"]));
    assert_eq!(one_of[1]["required"], json!(["stored_id"]));
    assert_eq!(one_of[0]["additionalProperties"], json!(false));
    assert_eq!(one_of[1]["additionalProperties"], json!(false));
}

// ── ingest_batch: source-agnostic JSON batch operation (COD-443) ───────────

#[tokio::test]
async fn ingest_batch_uses_one_declared_contract_over_http_and_dispatch() {
    let state = AppState::with_fixtures();
    let batch: Value = serde_json::from_str(include_str!("fixtures/ingest-batch.json"))
        .expect("ingest batch fixture is valid JSON");

    let direct = via_dispatch(&state, "ingest_batch", json!({"body": batch})).await;
    let res = http(
        &state,
        Request::post("/ingest/batches")
            .header("content-type", "application/json")
            .header("x-request-context", "test-context")
            .body(Body::from(serde_json::to_string(&batch).unwrap()))
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await, direct);
    assert_eq!(direct["accepted"], json!(2));
}

#[tokio::test]
async fn generated_cli_and_mcp_expose_the_batch_contract() {
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: notes_example::generated_cli::GeneratedCommand,
    }
    let cli = Cli::try_parse_from([
        "notes",
        "ingest-batch",
        "--replay-key",
        "herdr:cursor:42",
        "--batch-hash",
        "sha256:fixture",
        "--event",
        r#"{"type":"workspace_created"}"#,
        "--event",
        r#"{"type":"pane_agent_status_changed"}"#,
    ])
    .expect("batch flags parse");
    let notes_example::generated_cli::GeneratedCommand::IngestBatch(args) = cli.command else {
        panic!("expected ingest-batch subcommand");
    };
    let parameters =
        notes_example::generated_cli::GeneratedCommand::IngestBatch(args).parameters_json();
    assert_eq!(parameters["events"].as_array().unwrap().len(), 2);

    // The CLI representation is explicitly repeated JSON strings, so prove
    // the one consumer dispatch normalizes it before applying the operation.
    let state = AppState::with_fixtures();
    let receipt = execute_operation(
        &state,
        "ingest_batch",
        GeneratedOperationInput {
            path: std::collections::BTreeMap::new(),
            query: std::collections::BTreeMap::new(),
            body: parameters,
        },
    )
    .await
    .expect("CLI batch dispatch succeeds");
    assert_eq!(receipt["accepted"], json!(2));

    let mcp: Value = serde_json::from_str(include_str!("../generated/mcp.json")).unwrap();
    let tool = mcp["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == json!("ingest_batch"))
        .expect("ingest_batch tool present");
    assert_eq!(
        tool["inputSchema"]["properties"]["events"]["type"],
        json!("array")
    );
    assert_eq!(
        tool["inputSchema"]["properties"]["events"]["minItems"],
        json!(1)
    );
    assert_eq!(
        tool["inputSchema"]["required"],
        json!(["replay_key", "batch_hash", "events"])
    );
}

// ── undeclared inputs (HYDRA-42) ──────────────────────────────────────────

async fn assert_undeclared(
    res: axum::response::Response,
    operation: &str,
    location: &str,
    key: &str,
    declared: Value,
) {
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let body = body_json(res).await;
    assert_eq!(body["error"], json!("undeclared input"));
    assert_eq!(body["operation"], json!(operation));
    assert_eq!(body["location"], json!(location));
    assert_eq!(body["key"], json!(key));
    assert_eq!(body["declared"], declared);
}

#[tokio::test]
async fn undeclared_query_keys_are_rejected_by_name_on_every_http_shape() {
    let state = AppState::with_fixtures();
    let cases = [
        ("/notes?limit=1&bogus=1", "list_notes", json!(["limit"])),
        ("/notes/n1?bogus=1", "get_note", json!([])),
        ("/stats?bogus=1", "note_stats", json!([])),
        ("/events/stream?bogus=1", "subscribe_events", json!([])),
    ];
    for (path, operation, declared) in cases {
        let res = http(&state, Request::get(path).body(Body::empty()).unwrap()).await;
        assert_undeclared(res, operation, "query", "bogus", declared).await;
    }
    let res = http(
        &state,
        Request::post("/hooks/echo?bogus=1")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap(),
    )
    .await;
    assert_undeclared(res, "echo_raw", "query", "bogus", json!([])).await;
}

#[tokio::test]
async fn undeclared_body_key_is_rejected_and_write_does_not_run() {
    let state = AppState::with_fixtures();
    let res = http(
        &state,
        Request::post("/notes")
            .header("content-type", "application/json")
            .header("x-request-context", "test-context")
            .body(Body::from(
                serde_json::to_string(&json!({"title": "t", "body": "b", "bogus": true})).unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert_undeclared(
        res,
        "create_note",
        "body",
        "bogus",
        json!(["title", "body"]),
    )
    .await;
    let res = http(&state, Request::get("/stats").body(Body::empty()).unwrap()).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await["count"], json!(2));
}

#[tokio::test]
async fn declared_inputs_still_work_on_http_and_streaming_bindings() {
    let state = AppState::with_fixtures();
    let res = http(
        &state,
        Request::get("/notes?limit=1").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await.as_array().unwrap().len(), 1);

    let res = http(
        &state,
        Request::get("/events/stream").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);

    let res = http(
        &state,
        Request::post("/hooks/echo")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
}
