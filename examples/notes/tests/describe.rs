//! Generated `describe` acceptance (HYDRA-41): the compiled-in data in the
//! CLI and the read-only HTTP route agree with the committed contract.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::Value;
use tower::util::ServiceExt;

fn contract() -> Value {
    serde_json::from_str(include_str!("../generated/contract.json"))
        .expect("committed contract.json is JSON")
}

fn operation<'a>(contract: &'a Value, name: &str) -> &'a Value {
    contract["operations"]
        .as_array()
        .expect("operations array")
        .iter()
        .find(|operation| operation["name"] == name)
        .expect("operation present")
}

/// A directory with no Hydra project files, proving `describe` reads only the
/// compiled-in contract.
fn empty_dir() -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("describe-empty-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("empty describe directory");
    dir
}

#[tokio::test]
async fn contract_route_serves_the_committed_document() {
    let response = notes_example::http_router(notes_example::AppState::with_fixtures())
        .oneshot(
            Request::builder()
                .uri("/contract")
                .body(Body::empty())
                .expect("contract request"),
        )
        .await
        .expect("router call");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE]
            .to_str()
            .expect("content-type header"),
        "application/json"
    );
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("contract body");
    assert_eq!(&bytes[..], include_bytes!("../generated/contract.json"));
    let served: Value = serde_json::from_slice(&bytes).expect("served contract JSON");
    assert_eq!(served, contract());
}

#[test]
fn contract_parameter_locations_match_generated_mcp_locations() {
    let contract = contract();
    let mcp: Value =
        serde_json::from_str(include_str!("../generated/mcp.json")).expect("generated MCP JSON");
    let locations = mcp["locations"].as_object().expect("location table");

    for operation in contract["operations"].as_array().expect("operations") {
        let name = operation["name"].as_str().expect("operation name");
        let Some(table) = locations.get(name).and_then(Value::as_object) else {
            continue;
        };
        for parameter in operation["parameters"].as_array().expect("parameters") {
            let parameter_name = parameter["name"].as_str().expect("parameter name");
            assert_eq!(
                table.get(parameter_name).and_then(Value::as_str),
                parameter["location"].as_str(),
                "location mismatch for {name}.{parameter_name}"
            );
        }
    }

    let subscribe_events = operation(&contract, "subscribe_events");
    assert_eq!(subscribe_events["delivery"], "sse");
    assert_eq!(subscribe_events["surfaces"], serde_json::json!(["http"]));
    let compact_notes = operation(&contract, "compact_notes");
    assert_eq!(compact_notes["delivery"], "unary");
    assert_eq!(compact_notes["surfaces"], serde_json::json!(["cli"]));
    assert!(locations.get("subscribe_events").is_none());
    assert!(locations.get("compact_notes").is_none());
}

#[test]
fn describe_cli_reads_compiled_contract_from_an_empty_directory() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_notes-cli"))
        .args(["describe", "--json"])
        .current_dir(empty_dir())
        .output()
        .expect("run notes-cli describe");
    assert!(
        output.status.success(),
        "describe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let printed: Value =
        serde_json::from_slice(&output.stdout).expect("describe --json emits JSON");
    assert_eq!(printed, contract());
}

#[test]
fn describe_cli_prints_one_operation_and_rejects_unknown_names() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_notes-cli"))
        .args(["describe", "annotate_note"])
        .current_dir(empty_dir())
        .output()
        .expect("run notes-cli describe operation");
    assert!(
        output.status.success(),
        "describe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).expect("describe text is UTF-8");
    assert!(text.contains("annotate_note — POST /notes/{note_id}/annotate"));
    assert!(text.contains("inputs:"));
    assert!(text.contains("- attachments (body, optional, json):"));
    assert!(text.contains("- note_id (path, required, string): Note ID to annotate."));

    let unknown = std::process::Command::new(env!("CARGO_BIN_EXE_notes-cli"))
        .args(["describe", "does_not_exist"])
        .current_dir(empty_dir())
        .output()
        .expect("run notes-cli describe unknown");
    assert!(!unknown.status.success());
    assert_eq!(unknown.stdout.len(), 0);
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("unknown operation: does_not_exist"));
}
