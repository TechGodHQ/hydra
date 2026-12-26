//! Ported from iris-codegen's test suite, extended for hydra's config knob
//! and location metadata.

use std::{
    collections::BTreeMap,
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Query,
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use clap::Parser;
use hydra_codegen::{
    GenerateConfig, generate_all, validate_generation, verify_generated, write_generated,
};
use hydra_core::{ApiDefinition, Delivery, HttpMethod, Operation, Parameter, ParameterLocation};
use pretty_assertions::assert_eq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};
use tower::ServiceExt;

#[allow(dead_code)]
mod raw_http_response_fixture {
    include!("fixtures/raw-http-response/generated/http.rs");
}

#[derive(Clone, Default)]
struct RawResponseFixtureState;

#[allow(clippy::unused_async)]
async fn raw_response_dispatch(
    _state: &RawResponseFixtureState,
    operation: &str,
    input: raw_http_response_fixture::GeneratedOperationInput,
) -> Vec<u8> {
    assert_eq!(operation, "fetch_bytes");
    assert_eq!(
        input.path.get("object_id").map(String::as_str),
        Some("blob-7")
    );
    assert_eq!(input.body["metadata"]["label"], "fixture");
    match input.query.get("mode").map(String::as_str) {
        Some("empty") => Vec::new(),
        Some("binary") => vec![0x00, 0xff, 0x80, 0x0a, 0x0d, 0x7f],
        other => panic!("unexpected fixture mode: {other:?}"),
    }
}

const RAW_RESPONSE_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const RAW_RESPONSE_MAX_BYTES: usize = 1024 * 1024;

async fn raw_response_http_request(address: SocketAddr, mode: &str) -> (u16, String, Vec<u8>) {
    let body = r#"{"metadata":{"label":"fixture"}}"#;
    let request = format!(
        "POST /objects/blob-7/bytes?mode={mode} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let response = tokio::time::timeout(RAW_RESPONSE_REQUEST_TIMEOUT, async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream
            .take((RAW_RESPONSE_MAX_BYTES + 1) as u64)
            .read_to_end(&mut response)
            .await
            .unwrap();
        response
    })
    .await
    .expect("raw-response loopback request exceeded its timeout");
    assert!(
        response.len() <= RAW_RESPONSE_MAX_BYTES,
        "raw-response fixture exceeded the response byte bound"
    );
    let separator = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("raw-response HTTP response must include a header terminator");
    let headers = String::from_utf8(response[..separator].to_vec())
        .expect("raw-response HTTP headers must be UTF-8");
    let status = headers
        .lines()
        .next()
        .expect("HTTP status line")
        .split_whitespace()
        .nth(1)
        .expect("HTTP status code")
        .parse()
        .expect("numeric HTTP status code");
    let body = response[separator + 4..].to_vec();
    (status, headers, body)
}

#[tokio::test]
async fn raw_response_returns_exact_empty_and_non_utf8_bytes_over_loopback() {
    let app = raw_http_response_fixture::generated_router().with_state(RawResponseFixtureState);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, shutdown_signal) = oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_signal.await;
            })
            .await
            .unwrap();
    });

    for (mode, expected_body) in [
        ("empty", Vec::new()),
        ("binary", vec![0x00, 0xff, 0x80, 0x0a, 0x0d, 0x7f]),
    ] {
        let (status, headers, body) = raw_response_http_request(address, mode).await;
        assert_eq!(status, 200, "raw response status must be fixed at 200");
        let content_types = headers
            .lines()
            .filter_map(|line| line.split_once(':'))
            .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .map(|(_, value)| value.trim())
            .collect::<Vec<_>>();
        assert_eq!(content_types, ["application/octet-stream"]);
        assert_eq!(body, expected_body, "mode {mode} must preserve exact bytes");
        println!(
            "raw-response mode={mode}: HTTP {status}, Content-Type=application/octet-stream, body={body:?}"
        );
    }

    shutdown.send(()).unwrap();
    server.await.unwrap();
}

#[allow(dead_code)]
mod http_error_responses_fixture {
    include!("fixtures/http-error-responses/http.rs");
}

#[derive(Clone, Default)]
struct HttpErrorFixtureState;

#[allow(clippy::unused_async)]
async fn http_error_fixture_dispatch(
    _state: &HttpErrorFixtureState,
    operation: &str,
    input: http_error_responses_fixture::GeneratedOperationInput,
) -> Response {
    assert_eq!(operation, "read_events", "fixture dispatch is unary-only");
    match input.query.get("mode").map(String::as_str) {
        Some("limited") => http_error_responses_fixture::read_events_http_errors::rate_limited(
            "30".to_owned(),
            Some("backoff".to_owned()),
        )
        .into_response(),
        _ => axum::Json(serde_json::json!({"events": []})).into_response(),
    }
}

#[allow(dead_code, clippy::missing_const_for_fn)]
fn bind_runtime_sse_subscribe_events(
    router: Router<HttpErrorFixtureState>,
) -> Router<HttpErrorFixtureState> {
    router.route("/events/stream", get(http_error_fixture_sse))
}

async fn http_error_fixture_sse(Query(query): Query<BTreeMap<String, String>>) -> Response {
    match query.get("mode").map(String::as_str) {
        Some("invalid") => {
            http_error_responses_fixture::subscribe_events_http_errors::invalid_replay_cursor()
                .into_response()
        }
        Some("expired") => {
            http_error_responses_fixture::subscribe_events_http_errors::replay_cursor_expired(Some(
                "cursor-17".to_owned(),
            ))
            .into_response()
        }
        Some("expired-without-oldest") => {
            http_error_responses_fixture::subscribe_events_http_errors::replay_cursor_expired(None)
                .into_response()
        }
        Some("unavailable") => {
            http_error_responses_fixture::subscribe_events_http_errors::stream_unavailable()
                .into_response()
        }
        _ => StatusCode::NO_CONTENT.into_response(),
    }
}

fn context_page_definition() -> ApiDefinition {
    // Pagination retention/replay and the concrete `ContextPage.next_cursor`
    // value are consumer-owned. Hydra only projects this explicit unary
    // operation and preserves its dispatch result without domain semantics.
    ApiDefinition {
        models: std::collections::BTreeMap::new(),
        operations: vec![Operation {
            name: "get_context_page".into(),
            description: "Read one cursor-paginated context page.".into(),
            method: HttpMethod::Get,
            path: "/v1/context".into(),
            read: true,
            output_type: "ContextPage".into(),
            output_schema: None,
            parameters: vec![
                Parameter {
                    name: "limit".into(),
                    description: "Maximum records to return.".into(),
                    ty: hydra_core::ParameterType::U32,
                    required: false,
                    location: ParameterLocation::Query,
                    schema: None,
                    cli: None,
                },
                Parameter {
                    name: "cursor".into(),
                    description: "Opaque cursor from ContextPage.next_cursor.".into(),
                    ty: hydra_core::ParameterType::String,
                    required: false,
                    location: ParameterLocation::Query,
                    schema: None,
                    cli: None,
                },
            ],
            delivery: Delivery::Unary,
            surfaces: Some(vec![
                hydra_core::Surface::Cli,
                hydra_core::Surface::Http,
                hydra_core::Surface::Mcp,
                hydra_core::Surface::TsClient,
            ]),
            cli_command: None,
            cli_output_flags: vec![],
            http_error_responses: vec![],
            raw_request: false,
            raw_response: false,
            raw_response_content_type: None,
        }],
    }
}

fn sample_definition() -> ApiDefinition {
    ApiDefinition {
        models: std::collections::BTreeMap::new(),
        operations: vec![Operation {
            name: "list_items".into(),
            description: "List items.".into(),
            method: HttpMethod::Get,
            path: "/items".into(),
            read: true,
            output_type: "Vec<Item>".into(),
            output_schema: None,
            parameters: vec![Parameter {
                name: "limit".into(),
                description: "Max items.".into(),
                ty: hydra_core::ParameterType::U32,
                required: false,
                location: ParameterLocation::Query,
                schema: None,
                cli: None,
            }],
            delivery: Delivery::Unary,
            surfaces: None,
            cli_command: None,
            cli_output_flags: vec![],
            http_error_responses: vec![],
            raw_request: false,
            raw_response: false,
            raw_response_content_type: None,
        }],
    }
}

fn nested_ts_schema_fixture_definition() -> ApiDefinition {
    hydra_core::load_api_definition(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/nested-ts-schema/api/operations.yaml"
    ))
    .expect("nested TypeScript schema fixture must load")
}

fn raw_response_fixture_definition() -> ApiDefinition {
    hydra_core::load_api_definition(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/raw-http-response/api/operations.yaml"
    ))
    .expect("raw-response fixture definition must load")
}

fn raw_response_fixture_config() -> GenerateConfig {
    serde_yaml::from_str(include_str!("fixtures/raw-http-response/hydra.yaml"))
        .expect("raw-response fixture config must parse")
}

fn validate_raw_response_operation(operation: Operation) -> anyhow::Result<()> {
    hydra_core::validate::validate_definition(&ApiDefinition {
        models: std::collections::BTreeMap::new(),
        operations: vec![operation],
    })
}

#[test]
fn generates_all_four_surfaces_from_definition() {
    let artifacts = generate_all(&sample_definition(), &GenerateConfig::default());
    assert!(artifacts.cli_rs.contains("ListItems(ListItemsArgs)"));
    assert!(
        artifacts
            .http_rs
            .contains(".route(\"/items\", get(list_items))")
    );
    assert!(artifacts.mcp_json.contains("\"list_items\""));
    assert!(artifacts.ts_client_ts.contains("export class HydraClient"));
    assert!(artifacts.ts_client_ts.contains("async listItems"));
}

#[test]
fn config_dispatch_fn_flows_into_http_handlers() {
    let config = GenerateConfig {
        http_dispatch_fn: "crate::my_dispatch".into(),
        http_state_type: "crate::MyState".into(),
        ..GenerateConfig::default()
    };
    let artifacts = generate_all(&sample_definition(), &config);
    assert!(artifacts.http_rs.contains("crate::my_dispatch("));

    assert!(artifacts.http_rs.contains("State<crate::MyState>"));
    assert!(artifacts.http_rs.contains("Router<crate::MyState>"));
}

#[test]
fn adding_operation_changes_every_surface() {
    let mut definition = sample_definition();
    let before = generate_all(&definition, &GenerateConfig::default());
    definition.operations.push(Operation {
        name: "create_item".into(),
        description: "Create an item.".into(),
        method: HttpMethod::Post,
        path: "/items".into(),
        read: false,
        output_type: "Item".into(),
        output_schema: None,
        parameters: vec![],
        delivery: Delivery::Unary,
        surfaces: None,
        cli_command: None,
        cli_output_flags: vec![],
        http_error_responses: vec![],
        raw_request: false,
        raw_response: false,
        raw_response_content_type: None,
    });
    let after = generate_all(&definition, &GenerateConfig::default());
    assert_ne!(before.cli_rs, after.cli_rs);
    assert_ne!(before.http_rs, after.http_rs);
    assert_ne!(before.mcp_json, after.mcp_json);
    assert_ne!(before.ts_client_ts, after.ts_client_ts);
}

#[test]
fn surface_allowlist_hides_operations_per_surface() {
    let mut definition = sample_definition();
    definition.operations[0].surfaces =
        Some(vec![hydra_core::Surface::Http, hydra_core::Surface::Mcp]);
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    assert!(!artifacts.cli_rs.contains("ListItems"), "CLI must be empty");
    assert!(artifacts.http_rs.contains("list_items"));
    assert!(artifacts.mcp_json.contains("list_items"));
    assert!(!artifacts.ts_client_ts.contains("listItems"));
}

#[test]
fn sse_operations_are_excluded_from_mcp_and_unary_routes() {
    let mut definition = sample_definition();
    definition.operations.push(Operation {
        name: "subscribe_events".into(),
        description: "Stream events.".into(),
        method: HttpMethod::Get,
        path: "/events".into(),
        read: true,
        output_type: "Event".into(),
        output_schema: None,
        parameters: vec![],
        delivery: Delivery::Sse,
        surfaces: Some(vec![hydra_core::Surface::Http, hydra_core::Surface::Cli]),
        cli_command: Some("watch".into()),
        cli_output_flags: vec![],
        http_error_responses: vec![],
        raw_request: false,
        raw_response: false,
        raw_response_content_type: None,
    });
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    assert!(!artifacts.mcp_json.contains("subscribe_events"));
    assert!(!artifacts.http_rs.contains("async fn subscribe_events("));
    assert!(artifacts.http_rs.contains("bind_subscribe_events"));
    assert!(!artifacts.ts_client_ts.contains("subscribeEvents"));
    // CLI command override flows through
    assert!(artifacts.cli_rs.contains("Watch(WatchArgs)"));
}

#[test]
fn mcp_locations_metadata_is_emitted() {
    let artifacts = generate_all(&sample_definition(), &GenerateConfig::default());
    let parsed: serde_json::Value = serde_json::from_str(&artifacts.mcp_json).unwrap();
    assert_eq!(
        parsed["locations"]["list_items"]["limit"],
        serde_json::json!("query")
    );
}

#[test]
fn unary_cursor_pagination_projects_deterministically_across_surfaces() {
    let definition = context_page_definition();
    assert!(hydra_core::validate::validate_definition(&definition).is_ok());

    let first = generate_all(&definition, &GenerateConfig::default());
    let second = generate_all(&definition, &GenerateConfig::default());
    assert_eq!(first.cli_rs, second.cli_rs);
    assert_eq!(first.http_rs, second.http_rs);
    assert_eq!(first.mcp_json, second.mcp_json);
    assert_eq!(first.ts_client_ts, second.ts_client_ts);

    assert!(first.cli_rs.contains("GetContextPage(GetContextPageArgs)"));
    assert!(first.cli_rs.contains("pub limit: Option<u32>"));
    assert!(first.cli_rs.contains("pub cursor: Option<String>"));
    assert!(
        first
            .http_rs
            .contains(".route(\"/v1/context\", get(get_context_page))")
    );
    assert!(
        first
            .http_rs
            .contains("Query(query): Query<BTreeMap<String, String>>")
    );
    assert!(first.http_rs.contains(
        "GeneratedOperationInput {\n            path: BTreeMap::new(),\n            query,"
    ));

    let mcp: serde_json::Value = serde_json::from_str(&first.mcp_json).unwrap();
    assert_eq!(
        mcp["tools"][0]["name"],
        serde_json::json!("get_context_page")
    );
    assert_eq!(
        mcp["tools"][0]["inputSchema"]["properties"]["limit"]["type"],
        serde_json::json!("integer")
    );
    assert_eq!(
        mcp["tools"][0]["inputSchema"]["properties"]["cursor"]["type"],
        serde_json::json!("string")
    );
    assert_eq!(
        mcp["locations"]["get_context_page"]["limit"],
        serde_json::json!("query")
    );
    assert_eq!(
        mcp["locations"]["get_context_page"]["cursor"],
        serde_json::json!("query")
    );
    assert!(
        first
            .ts_client_ts
            .contains("export interface GetContextPageParams")
    );
    assert!(first.ts_client_ts.contains("async getContextPage"));
    assert!(
        first
            .ts_client_ts
            .contains("url.searchParams.set(\"cursor\"")
    );
}

#[test]
fn typescript_client_projects_path_body_schema_and_auth_explicitly() {
    let mut definition = definition_with_attachments();
    definition.operations[0].method = HttpMethod::Post;
    definition.operations[0].read = false;
    definition.operations[0].path = "/items/{item_id}/parts/{part_id}".into();
    definition.operations[0].parameters.push(Parameter {
        name: "item_id".into(),
        description: "Item ID.".into(),
        ty: hydra_core::ParameterType::String,
        required: true,
        location: ParameterLocation::Path,
        schema: None,
        cli: None,
    });
    definition.operations[0].parameters.push(Parameter {
        name: "part_id".into(),
        description: "Part ID.".into(),
        ty: hydra_core::ParameterType::String,
        required: true,
        location: ParameterLocation::Path,
        schema: None,
        cli: None,
    });
    let config = GenerateConfig {
        ts_client_name: "NotesClient".into(),
        ..GenerateConfig::default()
    };
    let artifacts = generate_all(&definition, &config);
    assert!(artifacts.ts_client_ts.contains("export class NotesClient"));
    assert!(
        artifacts
            .ts_client_ts
            .contains("encodeURIComponent(String(params.item_id))")
    );
    assert!(
        artifacts
            .ts_client_ts
            .contains("encodeURIComponent(String(params.part_id))")
    );
    assert!(artifacts.ts_client_ts.contains("attachments?: Array<{"));
    assert!(artifacts.ts_client_ts.contains("mime_type: string"));
    assert!(
        artifacts
            .ts_client_ts
            .contains("headers.set(\"authorization\", `Bearer ${this.token}`)")
    );
    assert!(artifacts.ts_client_ts.contains("body: JSON.stringify({"));
}

#[test]
fn typescript_surface_can_be_selected_without_other_surfaces() {
    let mut definition = sample_definition();
    definition.operations[0].surfaces = Some(vec![hydra_core::Surface::TsClient]);
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    assert!(artifacts.ts_client_ts.contains("listItems"));
    assert!(!artifacts.cli_rs.contains("ListItems"));
    assert!(!artifacts.http_rs.contains("list_items"));
    assert!(!artifacts.mcp_json.contains("list_items"));
}

#[test]
fn typescript_output_option_uses_json_nullability() {
    let mut definition = sample_definition();
    definition.operations[0].output_type = "Option<Item>".into();
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    assert!(
        artifacts
            .ts_client_ts
            .contains("export type ListItemsResult = Item | null;")
    );
}

#[test]
fn typescript_json_schema_preserves_standard_null_union() {
    let mut definition = definition_with_attachments();
    definition.operations[0].parameters[1].schema = Some(serde_json::json!({
        "type": ["string", "null"]
    }));
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    assert!(
        artifacts
            .ts_client_ts
            .contains("attachments?: string | null;")
    );
}

#[test]
fn typescript_json_schema_preserves_nested_union_intersection_grouping() {
    let definition = nested_ts_schema_fixture_definition();
    hydra_core::validate::validate_definition(&definition)
        .expect("nested TypeScript schema fixture must validate");
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    let typescript = artifacts.ts_client_ts;

    assert!(typescript.contains("direct: (\"a\" | \"b\") & \"b\""));
    assert!(typescript.contains("enum_intersection: (\"red\" | \"blue\") & \"blue\""));
    assert!(typescript.contains("array: Array<(\"left\" | \"right\") & \"right\">"));
    assert!(
        typescript
            .contains("intersection: (\"nested-left\" | \"nested-right\") & \"nested-right\"")
    );
    assert!(typescript.contains("union: \"nested-a\" | \"nested-b\""));
}

#[test]
fn typescript_generation_rejects_config_and_output_name_collisions() {
    let invalid_config = GenerateConfig {
        ts_client_name: "class".into(),
        ..GenerateConfig::default()
    };
    assert!(invalid_config.validate().is_err());

    let mut definition = sample_definition();
    definition.operations[0].output_type = "ListItemsParams".into();
    let error = hydra_core::validate::validate_definition(&definition)
        .expect_err("output models must not shadow generated parameter types");
    assert!(
        error
            .to_string()
            .contains("collides with a generated TypeScript identifier")
    );
}

#[test]
fn sse_operations_opt_into_typescript_streaming_surface() {
    let mut operation = sample_definition().operations[0].clone();
    operation.name = "subscribe_events".into();
    operation.description = "Stream events.".into();
    operation.delivery = Delivery::Sse;
    operation.method = HttpMethod::Get;
    operation.read = true;
    operation.path = "/events".into();
    operation.output_type = "Event".into();
    operation.parameters = vec![];
    operation.surfaces = Some(vec![
        hydra_core::Surface::Http,
        hydra_core::Surface::TsClient,
    ]);

    let definition = ApiDefinition {
        models: std::collections::BTreeMap::new(),
        operations: vec![operation.clone()],
    };
    assert!(hydra_core::validate::validate_definition(&definition).is_ok());
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    assert!(artifacts.ts_client_ts.contains("export interface SseFrame"));
    assert!(artifacts.ts_client_ts.contains(
        "subscribeEvents(options: { signal?: AbortSignal } = {}): AsyncIterable<SseFrame>"
    ));
    assert!(artifacts.ts_client_ts.contains("new SseStream("));
    assert!(!artifacts.ts_client_ts.contains("Event ="));
    assert!(!artifacts.mcp_json.contains("subscribe_events"));

    let mut excluded = operation.clone();
    excluded.surfaces = Some(vec![hydra_core::Surface::Http]);
    let excluded_definition = ApiDefinition {
        models: std::collections::BTreeMap::new(),
        operations: vec![excluded],
    };
    assert!(hydra_core::validate::validate_definition(&excluded_definition).is_ok());
    let excluded_artifacts = generate_all(&excluded_definition, &GenerateConfig::default());
    assert!(!excluded_artifacts.ts_client_ts.contains("SseFrame"));
    assert!(!excluded_artifacts.ts_client_ts.contains("subscribeEvents"));

    let mut mcp = operation.clone();
    mcp.surfaces = Some(vec![
        hydra_core::Surface::Http,
        hydra_core::Surface::Mcp,
        hydra_core::Surface::TsClient,
    ]);
    let error = hydra_core::validate::validate_definition(&ApiDefinition {
        models: std::collections::BTreeMap::new(),
        operations: vec![mcp],
    })
    .expect_err("SSE must remain excluded from MCP even with a TypeScript client");
    assert!(error.to_string().contains("excluded from MCP"));

    let mut body = operation;
    body.parameters = vec![hydra_core::Parameter {
        name: "payload".into(),
        description: "Request body.".into(),
        location: hydra_core::ParameterLocation::Body,
        ty: hydra_core::ParameterType::String,
        required: false,
        schema: None,
        cli: None,
    }];
    let error = hydra_core::validate::validate_definition(&ApiDefinition {
        models: std::collections::BTreeMap::new(),
        operations: vec![body],
    })
    .expect_err("SSE with a request body must be rejected");
    assert!(error.to_string().contains("without a request body"));
}

#[test]
fn sse_operations_without_ts_client_opt_in_leave_unary_output_unchanged() {
    let unary = sample_definition();
    let baseline = generate_all(&unary, &GenerateConfig::default());

    let mut stream = unary.operations[0].clone();
    stream.name = "subscribe_events".into();
    stream.description = "Stream events.".into();
    stream.delivery = Delivery::Sse;
    stream.method = HttpMethod::Get;
    stream.read = true;
    stream.path = "/events".into();
    stream.parameters = vec![];
    stream.surfaces = Some(vec![hydra_core::Surface::Http, hydra_core::Surface::Cli]);

    let mut excluded = unary;
    excluded.operations.push(stream);
    let with_excluded_sse = generate_all(&excluded, &GenerateConfig::default());
    assert_eq!(baseline.ts_client_ts, with_excluded_sse.ts_client_ts);

    excluded.operations[1].surfaces = None;
    let with_default_sse = generate_all(&excluded, &GenerateConfig::default());
    assert_eq!(baseline.ts_client_ts, with_default_sse.ts_client_ts);
}

#[test]
fn sse_typescript_names_are_collision_checked() {
    let mut stream = sample_definition().operations[0].clone();
    stream.name = "subscribe_events".into();
    stream.delivery = Delivery::Sse;
    stream.method = HttpMethod::Get;
    stream.read = true;
    stream.path = "/events".into();
    stream.parameters = vec![];
    stream.surfaces = Some(vec![
        hydra_core::Surface::Http,
        hydra_core::Surface::TsClient,
    ]);

    let mut colliding = stream.clone();
    colliding.name = "subscribe__events".into();
    let error = hydra_core::validate::validate_definition(&ApiDefinition {
        models: std::collections::BTreeMap::new(),
        operations: vec![stream.clone(), colliding],
    })
    .expect_err("colliding SSE methods must be rejected");
    assert!(
        error
            .to_string()
            .contains("colliding TypeScript client methods")
    );

    let mut reserved = stream.clone();
    reserved.name = "open_sse".into();
    let error = hydra_core::validate::validate_definition(&ApiDefinition {
        models: std::collections::BTreeMap::new(),
        operations: vec![reserved],
    })
    .expect_err("SSE helper member names must be reserved");
    assert!(
        error
            .to_string()
            .contains("reserved TypeScript client method")
    );

    let mut output_collision = stream;
    output_collision.name = "stream_events".into();
    let mut unary = sample_definition().operations[0].clone();
    unary.output_type = "SseFrame".into();
    let error = hydra_core::validate::validate_definition(&ApiDefinition {
        models: std::collections::BTreeMap::new(),
        operations: vec![output_collision, unary],
    })
    .expect_err("an output model must not shadow the streaming record type");
    assert!(
        error
            .to_string()
            .contains("collides with a generated TypeScript identifier")
    );
}

#[test]
fn sse_client_name_cannot_shadow_streaming_runtime_types() {
    let mut stream = sample_definition().operations[0].clone();
    stream.name = "subscribe_events".into();
    stream.delivery = Delivery::Sse;
    stream.method = HttpMethod::Get;
    stream.read = true;
    stream.path = "/events".into();
    stream.parameters = vec![];
    stream.surfaces = Some(vec![
        hydra_core::Surface::Http,
        hydra_core::Surface::TsClient,
    ]);
    let definition = ApiDefinition {
        models: std::collections::BTreeMap::new(),
        operations: vec![stream],
    };

    for name in ["SseFrame", "SseStream"] {
        let config = GenerateConfig {
            ts_client_name: name.into(),
            ..GenerateConfig::default()
        };
        let error = validate_generation(&definition, &config)
            .expect_err("ts_client_name must not shadow the SSE streaming runtime types");
        assert!(
            error
                .to_string()
                .contains("collides with a generated TypeScript type"),
            "unexpected error for {name}: {error}"
        );
    }

    // Without an SSE operation in the TypeScript surface the streaming runtime
    // names are never emitted, so the same client class name stays valid.
    let unary = sample_definition();
    let config = GenerateConfig {
        ts_client_name: "SseFrame".into(),
        ..GenerateConfig::default()
    };
    assert!(validate_generation(&unary, &config).is_ok());
}

#[test]
fn rejects_typescript_method_and_type_collisions_before_generation() {
    let mut definition = sample_definition();
    definition.operations[0].name = "list_items".into();
    let mut colliding = definition.operations[0].clone();
    colliding.name = "list__items".into();
    definition.operations.push(colliding);
    let error = hydra_core::validate::validate_definition(&definition)
        .expect_err("double underscores must not collapse to one TypeScript method");
    assert!(
        error
            .to_string()
            .contains("colliding TypeScript client methods")
    );

    let mut reserved = sample_definition();
    reserved.operations[0].name = "request".into();
    let error = hydra_core::validate::validate_definition(&reserved)
        .expect_err("client helper names must be reserved");
    assert!(
        error
            .to_string()
            .contains("reserved TypeScript client method")
    );
}

#[test]
fn rejects_duplicate_operations() {
    let mut definition = sample_definition();
    definition.operations.push(definition.operations[0].clone());
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_path_placeholder_without_parameter() {
    let mut definition = sample_definition();
    definition.operations[0].path = "/items/{item_id}".into();
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_read_post_mismatch() {
    let mut definition = sample_definition();
    definition.operations[0].method = HttpMethod::Post;
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_reserved_generated_http_operation_names() {
    let mut definition = sample_definition();
    definition.operations[0].name = "generated_router".into();
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_empty_surfaces_list() {
    let mut definition = sample_definition();
    definition.operations[0].surfaces = Some(vec![]);
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_duplicate_surface_entries() {
    let mut definition = sample_definition();
    definition.operations[0].surfaces =
        Some(vec![hydra_core::Surface::Http, hydra_core::Surface::Http]);
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_non_kebab_cli_command() {
    let mut definition = sample_definition();
    definition.operations[0].cli_command = Some("List_Items".into());
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn raw_request_operation_generates_raw_handler() {
    let mut definition = sample_definition();
    definition.operations.push(Operation {
        name: "ingest_webhook".into(),
        description: "Receive a signed webhook.".into(),
        method: HttpMethod::Post,
        path: "/hooks/ingest".into(),
        read: false,
        output_type: "Value".into(),
        output_schema: None,
        parameters: vec![],
        delivery: Delivery::Unary,
        surfaces: Some(vec![hydra_core::Surface::Http]),
        cli_command: None,
        cli_output_flags: vec![],
        http_error_responses: vec![],
        raw_request: true,
        raw_response: false,
        raw_response_content_type: None,
    });
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    // Raw input struct emitted
    assert!(
        artifacts
            .http_rs
            .contains("pub struct GeneratedRawOperationInput")
    );
    // Raw handler shape: HeaderMap + Bytes extractors, raw dispatch fn
    assert!(artifacts.http_rs.contains("headers: HeaderMap,"));
    assert!(artifacts.http_rs.contains("raw_body: Bytes,"));
    assert!(
        artifacts
            .http_rs
            .contains("super::execute_generated_raw_operation(")
    );
    assert!(artifacts.http_rs.contains("raw_body: raw_body.to_vec(),"));
    // Route registered under the raw handler
    assert!(
        artifacts
            .http_rs
            .contains(".route(\"/hooks/ingest\", post(ingest_webhook))")
    );
    // Absent from CLI and MCP
    assert!(!artifacts.cli_rs.contains("ingest_webhook"));
    assert!(!artifacts.mcp_json.contains("ingest_webhook"));
    // Default dispatch lane untouched for the regular operation
    assert!(
        artifacts
            .http_rs
            .contains("super::execute_generated_operation(")
    );
}

#[test]
fn raw_request_operation_with_path_parameter_extracts_typed_path() {
    let mut definition = sample_definition();
    definition.operations.push(Operation {
        name: "ingest_hook".into(),
        description: "Receive a signed webhook for a source.".into(),
        method: HttpMethod::Post,
        path: "/hooks/{source}/ingest".into(),
        read: false,
        output_type: "Value".into(),
        output_schema: None,
        parameters: vec![Parameter {
            name: "source".into(),
            description: "Hook source identifier.".into(),
            ty: hydra_core::ParameterType::String,
            required: true,
            location: ParameterLocation::Path,
            schema: None,
            cli: None,
        }],
        delivery: Delivery::Unary,
        surfaces: Some(vec![hydra_core::Surface::Http]),
        cli_command: None,
        cli_output_flags: vec![],
        http_error_responses: vec![],
        raw_request: true,
        raw_response: false,
        raw_response_content_type: None,
    });
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    assert!(
        artifacts
            .http_rs
            .contains(".route(\"/hooks/{source}/ingest\", post(ingest_hook))")
    );
    // Path extractor present in the raw handler, body extraction absent;
    // the declared-input check still requires the query map (HYDRA-42).
    assert!(artifacts.http_rs.contains(
        "Path(path): Path<BTreeMap<String, String>>,\n    Query(query): Query<BTreeMap<String, String>>,\n    headers: HeaderMap,"
    ));
    assert!(!artifacts.http_rs.contains("Json(body)"));
}

#[test]
fn raw_request_byte_identical_when_flag_absent() {
    // The core determinism claim for this feature (COD-402 acceptance):
    // a definition with no raw_request operations must produce
    // byte-identical HTTP output to the pre-feature generator. The
    // fixture pair is the notes example as of v0.1.0 (f6ef2e6), before
    // echo_raw/raw_request existed.
    let expected = include_str!("fixtures/notes-pre-raw-http.rs");
    let definition: ApiDefinition =
        serde_yaml::from_str(include_str!("fixtures/notes-pre-raw-operations.yaml")).unwrap();
    assert!(
        definition
            .operations
            .iter()
            .all(|operation| !operation.raw_response
                && operation.raw_response_content_type.is_none())
    );
    // Config as of v0.1.0 (the fixture's provenance). The raw dispatch
    // knob is left at its default: it must not leak into output for
    // definitions that don't use raw operations.
    let config = GenerateConfig {
        http_dispatch_fn: "crate::execute_operation_http".to_string(),
        http_state_type: "crate::AppState".to_string(),
        sse_binding_prefix: "super::".to_string(),
        ..GenerateConfig::default()
    };
    let artifacts = generate_all(&definition, &config);
    assert!(!artifacts.http_rs.contains("GeneratedRawOperationInput"));
    assert!(!artifacts.http_rs.contains("HeaderMap"));
    assert_eq!(artifacts.http_rs, expected);
}

#[test]
fn raw_response_requires_explicit_mime_and_rejects_unsupported_combinations() {
    let base = raw_response_fixture_definition().operations.remove(0);
    assert!(validate_raw_response_operation(base.clone()).is_ok());

    let mut missing_mime = base.clone();
    missing_mime.raw_response_content_type = None;
    assert!(validate_raw_response_operation(missing_mime).is_err());

    for invalid_mime in [
        "",
        "application/*",
        "*/*",
        "text/plain; charset=utf-8",
        "text plain",
        "text/\nplain",
        "tëxt/plain",
        "text/plain/extra",
    ] {
        let mut invalid = base.clone();
        invalid.raw_response_content_type = Some(invalid_mime.to_owned());
        assert!(
            validate_raw_response_operation(invalid).is_err(),
            "invalid MIME value should fail: {invalid_mime:?}"
        );
    }

    let mut orphan_mime = base.clone();
    orphan_mime.raw_response = false;
    assert!(validate_raw_response_operation(orphan_mime).is_err());

    for surfaces in [
        None,
        Some(vec![hydra_core::Surface::Http, hydra_core::Surface::Cli]),
        Some(vec![hydra_core::Surface::Http, hydra_core::Surface::Mcp]),
        Some(vec![
            hydra_core::Surface::Http,
            hydra_core::Surface::TsClient,
        ]),
        Some(vec![hydra_core::Surface::Http, hydra_core::Surface::Http]),
    ] {
        let mut unsupported = base.clone();
        unsupported.surfaces = surfaces;
        assert!(validate_raw_response_operation(unsupported).is_err());
    }

    let mut streaming = base.clone();
    streaming.method = HttpMethod::Get;
    streaming.read = true;
    streaming.delivery = Delivery::Sse;
    assert!(validate_raw_response_operation(streaming).is_err());

    let mut raw_request = base.clone();
    raw_request
        .parameters
        .retain(|p| p.location != ParameterLocation::Body);
    raw_request.raw_request = true;
    assert!(validate_raw_response_operation(raw_request).is_err());

    let mut typed_errors = base.clone();
    typed_errors
        .http_error_responses
        .push(hydra_core::HttpErrorResponse {
            name: "not_found".to_owned(),
            status: 404,
            fields: vec![],
        });
    assert!(validate_raw_response_operation(typed_errors).is_err());

    let mut cli_command = base.clone();
    cli_command.cli_command = Some("fetch-bytes".to_owned());
    assert!(validate_raw_response_operation(cli_command).is_err());

    let mut cli_output_flag = base.clone();
    cli_output_flag
        .cli_output_flags
        .push(hydra_core::CliOutputFlag {
            flag: "verbose".to_owned(),
            field: "verbose".to_owned(),
            description: "Verbose output.".to_owned(),
        });
    assert!(validate_raw_response_operation(cli_output_flag).is_err());

    let mut cli_parameter = base;
    cli_parameter.parameters[0].cli = Some(hydra_core::CliOverride {
        flag: None,
        multiple: false,
        companions: vec![],
    });
    assert!(validate_raw_response_operation(cli_parameter).is_err());
}

#[test]
fn rejects_raw_request_with_non_http_surface() {
    let mut definition = sample_definition();
    definition.operations[0].raw_request = true;
    // surfaces: None means all surfaces — raw must be exactly [http]
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
    definition.operations[0].surfaces =
        Some(vec![hydra_core::Surface::Http, hydra_core::Surface::Mcp]);
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
    definition.operations[0].surfaces = Some(vec![hydra_core::Surface::Http]);
    assert!(hydra_core::validate::validate_definition(&definition).is_ok());
}

#[test]
fn rejects_raw_request_with_sse_or_body_params() {
    let mut definition = sample_definition();
    definition.operations[0].raw_request = true;
    definition.operations[0].surfaces = Some(vec![hydra_core::Surface::Http]);
    // body-location parameter is rejected (raw bytes replace Json body)
    definition.operations[0].parameters.push(Parameter {
        name: "payload".into(),
        description: "Body payload.".into(),
        ty: hydra_core::ParameterType::String,
        required: true,
        location: ParameterLocation::Body,
        schema: None,
        cli: None,
    });
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
    definition.operations[0].parameters.pop();
    // delivery: sse is rejected (raw is unary-only)
    definition.operations[0].delivery = Delivery::Sse;
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
    definition.operations[0].delivery = Delivery::Unary;
    assert!(hydra_core::validate::validate_definition(&definition).is_ok());
}

#[test]
fn committed_example_artifacts_are_current() {
    // Guards against editing generated/ by hand or forgetting `hydra write`.
    let root = env!("CARGO_MANIFEST_DIR");
    let err = hydra_codegen::verify_generated(
        format!("{root}/../../examples/notes/api/operations.yaml"),
        format!("{root}/../../examples/notes/generated"),
        &serde_yaml::from_str(include_str!("../../../examples/notes/hydra.yaml")).unwrap(),
    )
    .err()
    .map(|e| format!("prettier: {e:#}"));
    if let Some(e) = err {
        panic!("{e}");
    }
}

#[test]
fn raw_response_fixture_is_fresh_and_all_four_artifacts_are_deterministic() {
    let root = env!("CARGO_MANIFEST_DIR");
    let fixture_root = format!("{root}/tests/fixtures/raw-http-response");
    let definition_path = format!("{fixture_root}/api/operations.yaml");
    let generated_dir = format!("{fixture_root}/generated");
    let config = raw_response_fixture_config();
    verify_generated(&definition_path, &generated_dir, &config)
        .expect("committed finite raw-response fixture must be fresh");

    let definition = raw_response_fixture_definition();
    let first = generate_all(&definition, &config);
    let second = generate_all(&definition, &config);
    assert_eq!(first.cli_rs, second.cli_rs);
    assert_eq!(first.http_rs, second.http_rs);
    assert_eq!(first.mcp_json, second.mcp_json);
    assert_eq!(first.ts_client_ts, second.ts_client_ts);

    let temp = tempfile::tempdir().expect("temporary raw-response artifact directory");
    let first_dir = temp.path().join("first");
    let second_dir = temp.path().join("second");
    write_generated(&first_dir, &first).expect("write first raw-response artifacts");
    write_generated(&second_dir, &second).expect("write second raw-response artifacts");
    for artifact in ["cli.rs", "http.rs", "mcp.json", "ts-client/index.ts"] {
        let first_bytes = fs::read(first_dir.join(artifact)).expect("read first artifact");
        let second_bytes = fs::read(second_dir.join(artifact)).expect("read second artifact");
        assert_eq!(
            first_bytes, second_bytes,
            "two writes differ for {artifact}"
        );
    }
    assert_eq!(
        first.http_rs,
        include_str!("fixtures/raw-http-response/generated/http.rs"),
        "the compiled consumer fixture must match fresh generation"
    );
}

#[test]
fn committed_ts_client_fixture_is_fresh_and_rejects_stale_copy() {
    let root = env!("CARGO_MANIFEST_DIR");
    let definition_path = format!("{root}/../../examples/ts-client/api/operations.yaml");
    let generated_dir = format!("{root}/../../examples/ts-client/generated");
    let config: GenerateConfig =
        serde_yaml::from_str(include_str!("../../../examples/ts-client/hydra.yaml"))
            .expect("TypeScript fixture config parses");
    config
        .validate()
        .expect("TypeScript fixture config validates");

    verify_generated(&definition_path, &generated_dir, &config)
        .expect("committed Iris TypeScript fixture must be fresh");

    let definition = hydra_core::load_api_definition(&definition_path)
        .expect("committed Iris TypeScript fixture definition parses");
    let first = generate_all(&definition, &config);
    let second = generate_all(&definition, &config);
    assert_eq!(first.cli_rs, second.cli_rs);
    assert_eq!(first.http_rs, second.http_rs);
    assert_eq!(first.mcp_json, second.mcp_json);
    assert_eq!(first.ts_client_ts, second.ts_client_ts);
    assert!(
        !first.ts_client_ts.trim().is_empty(),
        "Iris fixture must emit a non-empty TypeScript projection"
    );

    let temp = tempfile::tempdir().expect("temporary generated-artifact directory");
    let first_dir = temp.path().join("first");
    let second_dir = temp.path().join("second");
    write_generated(&first_dir, &first).expect("write first TypeScript fixture copy");
    write_generated(&second_dir, &second).expect("write second TypeScript fixture copy");
    for artifact in ["cli.rs", "http.rs", "mcp.json", "ts-client/index.ts"] {
        assert_eq!(
            fs::read(first_dir.join(artifact)).expect("read first fixture artifact"),
            fs::read(second_dir.join(artifact)).expect("read second fixture artifact"),
            "two generated writes must be byte-identical for {artifact}"
        );
    }
    verify_generated(&definition_path, &first_dir, &config)
        .expect("fresh temporary Iris fixture copy must verify");

    let ts_path = first_dir.join("ts-client/index.ts");
    let ts = fs::read_to_string(&ts_path).expect("read copied TypeScript fixture");
    let stale_ts = ts.replacen(
        "this.name = \"ApiError\";",
        "this.name = \"ApiErrorV2\";",
        1,
    );
    assert_ne!(
        stale_ts, ts,
        "fixture must contain a type-correct value to mutate"
    );
    fs::write(&ts_path, stale_ts).expect("edit only copied TypeScript fixture");
    assert!(
        verify_generated(&definition_path, &first_dir, &config).is_err(),
        "freshness check must reject a stale TypeScript artifact even when its edit is type-correct"
    );

    write_generated(&first_dir, &first).expect("restore copied TypeScript fixture");
    verify_generated(&definition_path, &first_dir, &config)
        .expect("restored temporary Iris fixture copy must verify");
}

// ── json parameters + CLI representation overrides (COD-411) ───────────────

fn attachments_parameter() -> Parameter {
    Parameter {
        name: "attachments".into(),
        description: "Attachments to send.".into(),
        ty: hydra_core::ParameterType::Json,
        required: false,
        location: ParameterLocation::Body,
        schema: Some(serde_json::json!({
            "type": "array",
            "items": {
                "type": "object",
                "oneOf": [
                    {
                        "type": "object",
                        "properties": {
                            "mime_type": {"type": "string"},
                            "filename": {"type": "string"},
                            "data_base64": {"type": "string"}
                        },
                        "required": ["mime_type", "data_base64"],
                        "additionalProperties": false
                    },
                    {
                        "type": "object",
                        "properties": {
                            "stored_id": {"type": "string"}
                        },
                        "required": ["stored_id"],
                        "additionalProperties": false
                    }
                ]
            }
        })),
        cli: Some(hydra_core::CliOverride {
            flag: Some("attach".into()),
            multiple: true,
            companions: vec![hydra_core::CliCompanion {
                flag: "attach-mime".into(),
                field: "attach_mime".into(),
                description: "MIME type override for the corresponding --attach.".into(),
            }],
        }),
    }
}

fn definition_with_attachments() -> ApiDefinition {
    let mut definition = sample_definition();
    definition.operations[0]
        .parameters
        .push(attachments_parameter());
    definition
}

#[test]
fn json_parameter_cli_override_generates_repeatable_and_companion_flags() {
    let artifacts = generate_all(&definition_with_attachments(), &GenerateConfig::default());
    // Repeatable --attach flag with Append action
    assert!(
        artifacts.cli_rs.contains(
            "#[arg(long = \"attach\", action = clap::ArgAction::Append, required = false)]"
        )
    );
    // Companion --attach-mime flag, also repeatable, declared flag emitted
    assert!(artifacts.cli_rs.contains(
        "#[arg(long = \"attach-mime\", action = clap::ArgAction::Append)]\n    pub attach_mime: Option<Vec<String>>"
    ));
    // parameters_json maps the repeatable flag back to the wire name and
    // carries the companion alongside
    assert!(
        artifacts
            .cli_rs
            .contains("\"attachments\": args.attachments.clone().unwrap_or_default()")
    );
    assert!(
        artifacts
            .cli_rs
            .contains("\"attach_mime\": args.attach_mime.clone()")
    );
}

#[test]
fn json_parameter_schema_flows_into_mcp_input_schema() {
    let artifacts = generate_all(&definition_with_attachments(), &GenerateConfig::default());
    let parsed: serde_json::Value = serde_json::from_str(&artifacts.mcp_json).unwrap();
    let schema = &parsed["tools"][0]["inputSchema"]["properties"]["attachments"];
    assert_eq!(schema["type"], "array");
    assert!(schema["items"]["oneOf"].is_array());
    // The declared schema is embedded verbatim with the description merged in
    assert_eq!(schema["description"], "Attachments to send.");
}

#[test]
fn scalar_definitions_unchanged_by_feature() {
    // Definitions that don't use json params or cli overrides must produce
    // byte-identical CLI output (the pre-feature generator).
    let artifacts = generate_all(&sample_definition(), &GenerateConfig::default());
    assert!(
        artifacts
            .cli_rs
            .contains("#[arg(long)]\n    pub limit: Option<u32>,")
    );
    assert!(!artifacts.cli_rs.contains("ArgAction::Append"));
    assert!(!artifacts.cli_rs.contains("long = \""));
}

#[test]
fn cli_flag_override_without_multiple_keeps_scalar_shape() {
    let mut definition = sample_definition();
    definition.operations[0].parameters[0].cli = Some(hydra_core::CliOverride {
        flag: Some("max-items".into()),
        multiple: false,
        companions: vec![],
    });
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    assert!(artifacts.cli_rs.contains("#[arg(long = \"max-items\")]"));
    assert!(artifacts.cli_rs.contains("pub limit: Option<u32>,"));
    // parameters_json keeps the wire name `limit`
    assert!(artifacts.cli_rs.contains("\"limit\": args.limit.clone()"));
}

#[test]
fn rejects_json_parameter_without_schema() {
    let mut definition = definition_with_attachments();
    let parameter = &mut definition.operations[0].parameters[1];
    parameter.schema = None;
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_json_parameter_on_non_body_location() {
    let mut definition = definition_with_attachments();
    let parameter = &mut definition.operations[0].parameters[1];
    parameter.location = ParameterLocation::Query;
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_schema_on_scalar_parameter() {
    let mut definition = sample_definition();
    definition.operations[0].parameters[0].schema = Some(serde_json::json!({"type": "integer"}));
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_json_parameter_without_cli_block_on_cli_operation() {
    let mut definition = definition_with_attachments();
    definition.operations[0].parameters[1].cli = None;
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
    // ...but a json param is fine without cli on an operation that does not
    // generate the CLI surface
    definition.operations[0].surfaces =
        Some(vec![hydra_core::Surface::Http, hydra_core::Surface::Mcp]);
    assert!(hydra_core::validate::validate_definition(&definition).is_ok());
}

#[test]
fn rejects_cli_block_on_non_cli_operation() {
    let mut definition = definition_with_attachments();
    definition.operations[0].surfaces =
        Some(vec![hydra_core::Surface::Http, hydra_core::Surface::Mcp]);
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_multiple_on_scalar_parameter() {
    let mut definition = sample_definition();
    definition.operations[0].parameters[0].cli = Some(hydra_core::CliOverride {
        flag: None,
        multiple: true,
        companions: vec![],
    });
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_colliding_cli_flags() {
    let mut definition = definition_with_attachments();
    // The companion flag `attach-mime` collides with... nothing yet; make the
    // parameter's own flag collide with the companion.
    let parameter = &mut definition.operations[0].parameters[1];
    parameter.cli = Some(hydra_core::CliOverride {
        flag: Some("attach-mime".into()),
        multiple: true,
        companions: vec![hydra_core::CliCompanion {
            flag: "attach-mime".into(),
            field: "attach_mime".into(),
            description: "Colliding companion.".into(),
        }],
    });
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_non_kebab_flag_and_invalid_companion_field() {
    let mut definition = definition_with_attachments();
    let parameter = &mut definition.operations[0].parameters[1];
    parameter.cli = Some(hydra_core::CliOverride {
        flag: Some("Attach_Path".into()),
        multiple: true,
        companions: vec![],
    });
    assert!(hydra_core::validate::validate_definition(&definition).is_err());

    let mut definition = definition_with_attachments();
    let parameter = &mut definition.operations[0].parameters[1];
    parameter.cli = Some(hydra_core::CliOverride {
        flag: None,
        multiple: true,
        companions: vec![hydra_core::CliCompanion {
            flag: "attach-mime".into(),
            field: "attach-mime".into(), // not snake_case
            description: "Bad field.".into(),
        }],
    });
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

// ── review-panel regression tests (round 2) ────────────────────────────────

#[test]
fn companion_flag_name_is_emitted_not_derived() {
    // A companion whose flag diverges from the kebab derivation of its
    // field must emit the declared flag verbatim.
    let mut definition = definition_with_attachments();
    let parameter = &mut definition.operations[0].parameters[1];
    parameter.cli = Some(hydra_core::CliOverride {
        flag: Some("attach".into()),
        multiple: true,
        companions: vec![hydra_core::CliCompanion {
            flag: "mime-override".into(),
            field: "attach_mime".into(),
            description: "MIME override.".into(),
        }],
    });
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    assert!(artifacts.cli_rs.contains(
        "#[arg(long = \"mime-override\", action = clap::ArgAction::Append)]\n    pub attach_mime: Option<Vec<String>>"
    ));
}

#[test]
fn rejects_override_flag_colliding_with_default_parameter_flag() {
    // A default-shaped parameter's derived flag must collide with an
    // explicit override on another parameter.
    let mut definition = definition_with_attachments();
    // attachments has cli.flag = attach; rename the scalar `limit`
    // parameter's flag to `attach` — collision via the derived default?
    // No: limit's default flag is `limit`. Set attachments' flag to
    // `limit` instead.
    let parameter = &mut definition.operations[0].parameters[1];
    parameter.cli = Some(hydra_core::CliOverride {
        flag: Some("limit".into()),
        multiple: true,
        companions: vec![],
    });
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_companion_field_colliding_with_parameter_field() {
    let mut definition = definition_with_attachments();
    let parameter = &mut definition.operations[0].parameters[1];
    parameter.cli = Some(hydra_core::CliOverride {
        flag: Some("attach".into()),
        multiple: true,
        companions: vec![hydra_core::CliCompanion {
            flag: "limit-override".into(),
            field: "limit".into(), // collides with the `limit` parameter
            description: "Bad.".into(),
        }],
    });
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn rejects_cli_block_on_path_parameter() {
    let mut definition = definition_with_attachments();
    // Make the scalar limit parameter a path param with a cli block.
    definition.operations[0].parameters[0].location = ParameterLocation::Path;
    definition.operations[0].parameters[0].cli = Some(hydra_core::CliOverride {
        flag: Some("max".into()),
        multiple: false,
        companions: vec![],
    });
    // Path param needs matching placeholder; adjust the path.
    definition.operations[0].path = "/items/{limit}".into();
    assert!(hydra_core::validate::validate_definition(&definition).is_err());
}

#[test]
fn cli_block_without_flag_uses_default_long_attribute() {
    // cli: present, flag omitted: clap derives the flag from the field
    // name (kebab), so the plain #[arg(long)] attribute is emitted —
    // identical to the default shape.
    let mut definition = sample_definition();
    definition.operations[0].parameters[0].cli = Some(hydra_core::CliOverride {
        flag: None,
        multiple: false,
        companions: vec![],
    });
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    assert!(
        artifacts
            .cli_rs
            .contains("#[arg(long)]\n    pub limit: Option<u32>,")
    );
}

#[test]
fn required_multiple_flag_carries_required_true() {
    let mut definition = definition_with_attachments();
    let parameter = &mut definition.operations[0].parameters[1];
    parameter.required = true;
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    assert!(artifacts.cli_rs.contains("required = true"));
}

// ── CLI-only output flags (COD-486) ────────────────────────────────────────

mod cli_output_flags_fixture {
    include!("fixtures/cli-output-flags/cli.rs");
}

#[derive(Debug, Parser)]
#[command(name = "fixture")]
struct FixtureCli {
    #[command(subcommand)]
    command: cli_output_flags_fixture::GeneratedCommand,
}

fn cli_output_flags_definition() -> ApiDefinition {
    let definition: ApiDefinition =
        serde_yaml::from_str(include_str!("fixtures/cli-output-flags/operations.yaml"))
            .expect("fixture YAML parses");
    hydra_core::validate::validate_definition(&definition).expect("fixture definition validates");
    definition
}

fn parameters_json_section(cli: &str) -> &str {
    let start = cli
        .find("    pub fn parameters_json")
        .expect("generated CLI has parameters_json");
    let end = cli[start..]
        .find("\n}\n\n")
        .expect("GeneratedCommand impl closes after parameters_json");
    &cli[start..start + end + "\n}\n".len()]
}

#[test]
fn output_flags_compile_and_parse_as_boolean_presentation_options() {
    let absent = FixtureCli::try_parse_from([
        "fixture",
        "list-records",
        "--cursor",
        "checkpoint-1",
        "--query",
        "pending",
        "--label",
        "triage",
    ])
    .expect("absent output flag parses");
    match absent.command {
        cli_output_flags_fixture::GeneratedCommand::ListRecords(args) => {
            assert!(!args.include_cursor);
            assert_eq!(args.cursor.as_deref(), Some("checkpoint-1"));
            assert_eq!(args.query.as_deref(), Some("pending"));
            assert_eq!(args.label, Some(vec!["triage".to_owned()]));
        }
        _ => panic!("expected list-records command"),
    }

    let present = FixtureCli::try_parse_from([
        "fixture",
        "list-records",
        "--cursor",
        "checkpoint-1",
        "--include-cursor",
    ])
    .expect("present output flag parses");
    assert_eq!(present.command.operation_name(), "list_records");
    let params = present.command.parameters_json();
    match present.command {
        cli_output_flags_fixture::GeneratedCommand::ListRecords(args) => {
            assert!(args.include_cursor);
        }
        _ => panic!("expected list-records command"),
    }
    assert_eq!(
        params,
        serde_json::json!({"cursor": "checkpoint-1", "query": null, "label": null})
    );

    assert!(
        FixtureCli::try_parse_from(["fixture", "list-records", "--include-cursor=true",]).is_err(),
        "SetTrue must reject a supplied boolean value"
    );

    let zero_parameter = FixtureCli::try_parse_from(["fixture", "status", "--verbose"])
        .expect("zero-parameter output flag parses");
    let params = zero_parameter.command.parameters_json();
    match zero_parameter.command {
        cli_output_flags_fixture::GeneratedCommand::Status(args) => assert!(args.verbose),
        _ => panic!("expected status command"),
    }
    assert_eq!(params, serde_json::json!({}));
}

#[test]
fn output_flags_render_declared_help_from_compiled_cli() {
    let list_records_help = FixtureCli::try_parse_from(["fixture", "list-records", "--help"])
        .expect_err("list-records help exits through clap");
    assert_eq!(
        list_records_help.kind(),
        clap::error::ErrorKind::DisplayHelp,
        "list-records --help must render help"
    );
    let list_records_help = list_records_help.render().to_string();
    assert!(
        list_records_help.contains("--include-cursor"),
        "list-records help must expose the exact output flag: {list_records_help}"
    );
    assert!(
        list_records_help.contains("Include the checkpoint alongside each displayed record"),
        "list-records help must expose the declared output-flag description: {list_records_help}"
    );

    let status_help = FixtureCli::try_parse_from(["fixture", "status", "--help"])
        .expect_err("status help exits through clap");
    assert_eq!(
        status_help.kind(),
        clap::error::ErrorKind::DisplayHelp,
        "status --help must render help"
    );
    let status_help = status_help.render().to_string();
    assert!(
        status_help.contains("--verbose"),
        "status help must expose the exact output flag: {status_help}"
    );
    assert!(
        status_help.contains("Include verbose status presentation details"),
        "status help must expose the declared output-flag description: {status_help}"
    );
}

#[test]
fn output_flags_stay_out_of_request_and_mcp_projections() {
    let definition = cli_output_flags_definition();
    let with_output_flags = generate_all(&definition, &GenerateConfig::default());
    let mut without_output_flags = definition;
    for operation in &mut without_output_flags.operations {
        operation.cli_output_flags.clear();
    }
    let without_output_flags = generate_all(&without_output_flags, &GenerateConfig::default());

    assert_eq!(
        parameters_json_section(&with_output_flags.cli_rs),
        parameters_json_section(&without_output_flags.cli_rs),
        "presentation flags must not change request projection"
    );
    assert!(
        with_output_flags
            .cli_rs
            .contains("pub include_cursor: bool")
    );
    assert!(with_output_flags.cli_rs.contains("pub verbose: bool"));
    assert!(!with_output_flags.http_rs.contains("include_cursor"));
    assert!(!with_output_flags.http_rs.contains("verbose"));

    let mcp: serde_json::Value = serde_json::from_str(&with_output_flags.mcp_json).unwrap();
    assert!(
        mcp["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .any(|tool| tool["name"] == "list_records")
    );
    assert!(
        mcp["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .all(|tool| tool["name"] != "subscribe_events")
    );
    assert_eq!(
        mcp["tools"][0]["inputSchema"]["properties"]["cursor"]["type"],
        "string"
    );
    assert!(
        mcp["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .all(|tool| tool["inputSchema"]["properties"]
                .get("include_cursor")
                .is_none()),
        "output flags must not become MCP inputs"
    );
}

#[test]
fn output_flag_fixture_is_fresh_and_deterministic() {
    let definition = cli_output_flags_definition();
    let first = generate_all(&definition, &GenerateConfig::default());
    let second = generate_all(&definition, &GenerateConfig::default());
    assert_eq!(first.cli_rs, second.cli_rs);
    assert_eq!(first.http_rs, second.http_rs);
    assert_eq!(first.mcp_json, second.mcp_json);
    assert_eq!(first.ts_client_ts, second.ts_client_ts);
    assert!(
        !first.ts_client_ts.is_empty(),
        "fixture must emit a TypeScript projection"
    );

    let temp = tempfile::tempdir().expect("temporary generated-artifact directory");
    let first_dir = temp.path().join("first");
    let second_dir = temp.path().join("second");
    write_generated(&first_dir, &first).expect("write first generated artifact set");
    write_generated(&second_dir, &second).expect("write second generated artifact set");

    for artifact in ["cli.rs", "http.rs", "mcp.json", "ts-client/index.ts"] {
        assert_eq!(
            fs::read(first_dir.join(artifact)).expect("read first generated artifact"),
            fs::read(second_dir.join(artifact)).expect("read second generated artifact"),
            "two generated writes must be byte-identical for {artifact}"
        );
    }
    assert_eq!(
        fs::read_to_string(first_dir.join("cli.rs")).expect("read written CLI fixture"),
        include_str!("fixtures/cli-output-flags/cli.rs"),
        "committed compiled CLI fixture must match fresh generation"
    );
}

#[test]
fn output_flags_validate_the_complete_cli_namespace() {
    let mut definition = cli_output_flags_definition();
    definition.operations[0].cli_output_flags[0].flag = "include_cursor".into();
    assert!(hydra_core::validate::validate_definition(&definition).is_err());

    let mut definition = cli_output_flags_definition();
    definition.operations[0].cli_output_flags[0].field = "include-cursor".into();
    assert!(hydra_core::validate::validate_definition(&definition).is_err());

    let mut definition = cli_output_flags_definition();
    definition.operations[0].cli_output_flags[0].flag = "cursor".into();
    assert!(hydra_core::validate::validate_definition(&definition).is_err());

    let mut definition = cli_output_flags_definition();
    definition.operations[0].cli_output_flags[0].flag = "label".into();
    assert!(hydra_core::validate::validate_definition(&definition).is_err());

    let mut definition = cli_output_flags_definition();
    definition.operations[0].parameters[0].location = ParameterLocation::Path;
    definition.operations[0].path = "/records/{cursor}".into();
    definition.operations[0].cli_output_flags[0].field = "cursor".into();
    assert!(hydra_core::validate::validate_definition(&definition).is_err());

    let mut definition = cli_output_flags_definition();
    definition.operations[0].cli_output_flags[0].flag = "help".into();
    assert!(hydra_core::validate::validate_definition(&definition).is_err());

    let mut definition = cli_output_flags_definition();
    definition.operations[1].cli_output_flags[0].flag = "show-help-details".into();
    definition.operations[1].cli_output_flags[0].field = "help".into();
    let error = hydra_core::validate::validate_definition(&definition)
        .expect_err("clap's help argument ID must be reserved");
    assert!(error.to_string().contains("reserved help argument"));

    let mut definition = cli_output_flags_definition();
    definition.operations[0].parameters[0].name = "help".into();
    let error = hydra_core::validate::validate_definition(&definition)
        .expect_err("parameter fields must not collide with clap's help argument");
    assert!(error.to_string().contains("colliding CLI fields"));

    let mut definition = cli_output_flags_definition();
    definition.operations[0].parameters[1]
        .cli
        .as_mut()
        .unwrap()
        .companions[0]
        .flag = "help".into();
    let error = hydra_core::validate::validate_definition(&definition)
        .expect_err("companion flags must not collide with clap's --help flag");
    assert!(error.to_string().contains("colliding CLI flags"));

    let mut definition = cli_output_flags_definition();
    definition.operations[0].parameters[1]
        .cli
        .as_mut()
        .unwrap()
        .companions[0]
        .field = "help".into();
    let error = hydra_core::validate::validate_definition(&definition)
        .expect_err("companion fields must not collide with clap's help argument");
    assert!(error.to_string().contains("colliding CLI fields"));

    let mut definition = cli_output_flags_definition();
    definition.operations[1].cli_output_flags[0].field = "gen".into();
    let error = hydra_core::validate::validate_definition(&definition)
        .expect_err("Rust 2024's gen keyword must be rejected before generation");
    assert!(
        error
            .to_string()
            .contains("Rust-safe snake_case identifier")
    );

    for keyword in ["try", "yield"] {
        let mut definition = cli_output_flags_definition();
        definition.operations[1].cli_output_flags[0].field = keyword.into();
        let error = hydra_core::validate::validate_definition(&definition)
            .expect_err("all Rust 2024 keywords must be rejected before generation");
        assert!(
            error
                .to_string()
                .contains("Rust-safe snake_case identifier"),
            "{keyword} must be rejected as a generated field"
        );
    }

    let mut definition = cli_output_flags_definition();
    definition.operations[0]
        .cli_output_flags
        .push(hydra_core::CliOutputFlag {
            flag: "include-cursor".into(),
            field: "other_field".into(),
            description: "Duplicate flag.".into(),
        });
    assert!(hydra_core::validate::validate_definition(&definition).is_err());

    let mut definition = cli_output_flags_definition();
    definition.operations[0]
        .cli_output_flags
        .push(hydra_core::CliOutputFlag {
            flag: "other-flag".into(),
            field: "include_cursor".into(),
            description: "Duplicate field.".into(),
        });
    assert!(hydra_core::validate::validate_definition(&definition).is_err());

    let mut definition = cli_output_flags_definition();
    definition.operations[0].surfaces = Some(vec![hydra_core::Surface::Http]);
    let error = hydra_core::validate::validate_definition(&definition)
        .expect_err("output flags without CLI must fail");
    assert!(error.to_string().contains("cli_output_flags"));
}

#[test]
fn output_flags_use_the_actual_multiple_override_long_namespace() {
    // `multiple` emits an explicit `long = cli.effective_flag(field)`.
    // With no override, that preserves `record_ids` rather than clap's normal
    // kebab-case derivation, so the distinct presentation flag `record-ids`
    // must validate and generate alongside it.
    let mut definition = definition_with_attachments();
    let parameter = &mut definition.operations[0].parameters[1];
    parameter.name = "record_ids".into();
    parameter.cli = Some(hydra_core::CliOverride {
        flag: None,
        multiple: true,
        companions: vec![],
    });
    definition.operations[0].cli_output_flags = vec![hydra_core::CliOutputFlag {
        flag: "record-ids".into(),
        field: "show_record_ids".into(),
        description: "Show record identifiers in CLI output.".into(),
    }];

    hydra_core::validate::validate_definition(&definition)
        .expect("distinct emitted long flags validate");
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    assert!(artifacts.cli_rs.contains(
        "#[arg(long = \"record_ids\", action = clap::ArgAction::Append, required = false)]"
    ));
    assert!(artifacts.cli_rs.contains(
        "#[arg(long = \"record-ids\", action = clap::ArgAction::SetTrue)]\n    pub show_record_ids: bool"
    ));
}

#[test]
fn output_flag_yaml_rejects_unknown_keys() {
    let yaml = r"
operations:
  - name: status
    description: Read status.
    method: GET
    path: /status
    read: true
    output_type: Status
    parameters: []
    cli_output_flags:
      - flag: verbose
        field: verbose
        description: Show details.
        unknown: rejected
";
    assert!(serde_yaml::from_str::<ApiDefinition>(yaml).is_err());
}

// ── Typed HTTP error responses (COD-487) ───────────────────────────────────

fn http_error_responses_definition() -> ApiDefinition {
    let definition: ApiDefinition = serde_yaml::from_str(include_str!(
        "fixtures/http-error-responses/operations.yaml"
    ))
    .expect("HTTP-error fixture YAML parses");
    hydra_core::validate::validate_definition(&definition)
        .expect("HTTP-error fixture definition validates");
    definition
}

fn http_error_responses_config() -> GenerateConfig {
    GenerateConfig {
        http_dispatch_fn: "crate::http_error_fixture_dispatch".into(),
        http_state_type: "crate::HttpErrorFixtureState".into(),
        sse_binding_prefix: "crate::".into(),
        ..GenerateConfig::default()
    }
}

async fn http_error_fixture_response(uri: &str) -> Response {
    http_error_responses_fixture::bind_subscribe_events(
        http_error_responses_fixture::generated_router(),
    )
    .with_state(HttpErrorFixtureState)
    .oneshot(
        Request::builder()
            .uri(uri)
            .body(Body::empty())
            .expect("fixture request builds"),
    )
    .await
    .expect("generated fixture router returns a response")
}

async fn json_fixture_response(uri: &str) -> (StatusCode, String, serde_json::Value) {
    let response = http_error_fixture_response(uri).await;
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read generated response body");
    let value = serde_json::from_slice(&body).expect("generated response is JSON");
    (status, content_type, value)
}

#[tokio::test]
async fn http_error_responses_are_generated_and_execute_through_the_real_router() {
    // The existing SSE binding hook owns the handler. It returns generated
    // error constructors before a stream opens, so these error paths must be
    // normal JSON responses rather than an SSE content type or sentinel.
    let (status, content_type, body) = json_fixture_response("/events/stream?mode=invalid").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(content_type, "application/json");
    assert_eq!(body, serde_json::json!({"error": "invalid_replay_cursor"}));

    let (status, content_type, body) = json_fixture_response("/events/stream?mode=expired").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(content_type, "application/json");
    assert_eq!(
        body,
        serde_json::json!({
            "error": "replay_cursor_expired",
            "oldest_cursor": "cursor-17"
        })
    );

    let (status, content_type, body) =
        json_fixture_response("/events/stream?mode=expired-without-oldest").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(content_type, "application/json");
    assert_eq!(body, serde_json::json!({"error": "replay_cursor_expired"}));
    assert!(
        body.get("oldest_cursor").is_none(),
        "optional fields must be omitted rather than serialized as null"
    );

    // Unary operations use the same generated conversion types, without
    // changing the established generated dispatch signature.
    let (status, content_type, body) = json_fixture_response("/events?mode=limited").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(content_type, "application/json");
    assert_eq!(
        body,
        serde_json::json!({
            "error": "rate \u{1} \"limited\"",
            "retry_after": "30",
            "retry_hint": "backoff"
        })
    );

    let (status, content_type, body) =
        json_fixture_response("/events/stream?mode=unavailable").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(content_type, "application/json");
    assert_eq!(body, serde_json::json!({"error": "stream_unavailable"}));
}

#[test]
fn http_error_responses_preserve_non_http_projections_and_private_state() {
    let definition = http_error_responses_definition();
    let with_errors = generate_all(&definition, &http_error_responses_config());
    let mut without_errors = definition;
    for operation in &mut without_errors.operations {
        operation.http_error_responses.clear();
    }
    let without_errors = generate_all(&without_errors, &http_error_responses_config());

    assert_eq!(with_errors.cli_rs, without_errors.cli_rs);
    assert_eq!(with_errors.mcp_json, without_errors.mcp_json);
    assert!(with_errors.cli_rs.contains("ReadEvents(ReadEventsArgs)"));
    assert!(with_errors.mcp_json.contains("\"read_events\""));
    assert_ne!(with_errors.http_rs, without_errors.http_rs);
    assert!(
        with_errors
            .http_rs
            .contains("pub mod read_events_http_errors")
    );
    assert!(
        with_errors
            .http_rs
            .contains("pub mod subscribe_events_http_errors")
    );
    assert!(with_errors.http_rs.contains(
        "pub fn replay_cursor_expired(oldest_cursor: Option<String>) -> ReplayCursorExpiredResponse"
    ));
    assert!(
        with_errors
            .http_rs
            .contains("pub fn rate_limited(retry_after: String, retry_hint: Option<String>) -> RateLimitedResponse")
    );
    assert!(with_errors.http_rs.contains(
        "pub struct InvalidReplayCursorResponse {\n        body: InvalidReplayCursorBody,"
    ));
    assert!(!with_errors.http_rs.contains(
        "pub struct InvalidReplayCursorResponse {\n        pub body: InvalidReplayCursorBody,"
    ));
    assert!(with_errors.http_rs.contains(
        "(StatusCode::from_u16(400).expect(\"validated HTTP error status\"), Json(self.body)).into_response()"
    ));
    assert!(
        !with_errors.http_rs.contains(".route(\"/events/stream\""),
        "SSE retains its runtime binding rather than gaining a duplicate route"
    );
}

#[test]
fn http_error_response_fixture_is_fresh_and_byte_deterministic() {
    let definition = http_error_responses_definition();
    let config = http_error_responses_config();
    let first = generate_all(&definition, &config);
    let second = generate_all(&definition, &config);
    assert_eq!(first.cli_rs, second.cli_rs);
    assert_eq!(first.http_rs, second.http_rs);
    assert_eq!(first.mcp_json, second.mcp_json);
    assert_eq!(first.ts_client_ts, second.ts_client_ts);

    let temp = tempfile::tempdir().expect("temporary generated-artifact directory");
    let first_dir = temp.path().join("first");
    let second_dir = temp.path().join("second");
    write_generated(&first_dir, &first).expect("write first generated artifact set");
    write_generated(&second_dir, &second).expect("write second generated artifact set");
    for artifact in ["cli.rs", "http.rs", "mcp.json", "ts-client/index.ts"] {
        assert_eq!(
            fs::read(first_dir.join(artifact)).expect("read first generated artifact"),
            fs::read(second_dir.join(artifact)).expect("read second generated artifact"),
            "two generated writes must be byte-identical for {artifact}"
        );
    }
    assert_eq!(
        fs::read_to_string(first_dir.join("http.rs")).expect("read written HTTP fixture"),
        include_str!("fixtures/http-error-responses/http.rs"),
        "compiled committed HTTP fixture must match fresh generation"
    );

    // A historical no-error HTTP fixture remains byte-identical even after
    // adding the default-empty declaration to Operation.
    let no_error_definition: ApiDefinition =
        serde_yaml::from_str(include_str!("fixtures/notes-pre-raw-operations.yaml"))
            .expect("historic no-error YAML parses");
    let no_error_config = GenerateConfig {
        http_dispatch_fn: "crate::execute_operation_http".to_string(),
        http_state_type: "crate::AppState".to_string(),
        sse_binding_prefix: "super::".to_string(),
        ..GenerateConfig::default()
    };
    assert_eq!(
        generate_all(&no_error_definition, &no_error_config).http_rs,
        include_str!("fixtures/notes-pre-raw-http.rs")
    );
}

fn write_http_error_response_loader_fixture(
    temp: &tempfile::TempDir,
    name: &str,
    yaml: &str,
) -> PathBuf {
    let path = temp.path().join(format!("{name}.yaml"));
    fs::write(&path, yaml).expect("write temporary HTTP-error loader fixture");
    path
}

fn http_error_response_fixture_with_required_constant(constant: &str) -> String {
    include_str!("fixtures/http-error-responses/operations.yaml").replacen(
        "            const: \"rate \\u0001 \\\"limited\\\"\"",
        &format!("            const: {constant}"),
        1,
    )
}

fn http_error_response_fixture_with_optional_constant(constant: &str) -> String {
    const OPTIONAL_RETRY_HINT: &str =
        "          - name: retry_hint\n            type: string\n            required: false\n";

    include_str!("fixtures/http-error-responses/operations.yaml").replacen(
        OPTIONAL_RETRY_HINT,
        &format!("{OPTIONAL_RETRY_HINT}            const: {constant}\n"),
        1,
    )
}

/// The required and optional field scopes must both reject a supplied empty
/// string constant at the loader boundary, with the declaration identified.
fn assert_quoted_empty_string_const_rejected(temp: &tempfile::TempDir) {
    for (scope, field_name) in [("required", "error"), ("optional", "retry_hint")] {
        let yaml = match scope {
            "required" => http_error_response_fixture_with_required_constant("\"\""),
            "optional" => http_error_response_fixture_with_optional_constant("\"\""),
            _ => unreachable!("test scope is fixed"),
        };
        let fixture =
            write_http_error_response_loader_fixture(temp, &format!("{scope}-quoted-empty"), &yaml);
        let error = hydra_core::load_api_definition(&fixture).unwrap_err();
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains(&fixture.display().to_string()),
            "{scope} empty-string error must identify the definition source: {rendered}"
        );
        assert!(
            rendered.contains("declares const as an empty string"),
            "{scope} empty-string error must identify const: {rendered}"
        );
        assert!(
            rendered.contains(&format!(
                "operation read_events HTTP error response rate_limited field {field_name}"
            )),
            "{scope} empty-string error must identify the operation, response, and field: {rendered}"
        );
    }
}

#[test]
fn http_error_constant_loader_distinguishes_omission_from_explicit_non_strings() {
    let temp = tempfile::tempdir().expect("temporary loader fixture directory");

    // The committed fixture exercises escaped required strings, plus omitted
    // required and optional constants through the real YAML loader.
    let committed_fixture = write_http_error_response_loader_fixture(
        &temp,
        "committed",
        include_str!("fixtures/http-error-responses/operations.yaml"),
    );
    let definition = hydra_core::load_api_definition(&committed_fixture)
        .expect("committed HTTP-error fixture loads through the real boundary");
    let fields = &definition.operations[0].http_error_responses[0].fields;
    assert_eq!(
        fields[0].constant.as_deref(),
        Some("rate \u{0001} \"limited\"")
    );
    assert!(
        fields[1].constant.is_none(),
        "omitted required const is dynamic"
    );
    assert!(
        fields[2].constant.is_none(),
        "omitted optional const is dynamic"
    );
    assert!(generate_all(&definition, &http_error_responses_config()).http_rs.contains(
        "pub fn rate_limited(retry_after: String, retry_hint: Option<String>) -> RateLimitedResponse"
    ));

    // Quoted scalar text is valid declaration data, so long as it carries
    // content; it remains fixed rather than becoming a generated constructor
    // argument.
    for (name, declaration, expected) in [
        ("quoted-numeric", "\"42\"", "42"),
        ("quoted-boolean", "\"true\"", "true"),
    ] {
        let fixture = write_http_error_response_loader_fixture(
            &temp,
            name,
            &http_error_response_fixture_with_required_constant(declaration),
        );
        let definition = hydra_core::load_api_definition(&fixture)
            .unwrap_or_else(|error| panic!("{name} string constant must load: {error:#}"));
        assert_eq!(
            definition.operations[0].http_error_responses[0].fields[0]
                .constant
                .as_deref(),
            Some(expected)
        );
        assert!(generate_all(&definition, &http_error_responses_config()).http_rs.contains(
            "pub fn rate_limited(retry_after: String, retry_hint: Option<String>) -> RateLimitedResponse"
        ));
    }

    // A supplied empty string declares no fixed value; it must stop at
    // load_api_definition before generation, for both required and optional
    // fields.
    assert_quoted_empty_string_const_rejected(&temp);

    // Every supplied non-string form must stop at load_api_definition before
    // generation, for both required and optional fields.
    for (scope, field_name) in [("required", "error"), ("optional", "retry_hint")] {
        for (name, declaration) in [
            ("null", "null"),
            ("tilde", "~"),
            ("empty-value", ""),
            ("boolean", "true"),
            ("integer", "42"),
            ("float", "4.2"),
            ("sequence", "[unexpected]"),
            ("mapping", "{unexpected: value}"),
        ] {
            let yaml = match scope {
                "required" => http_error_response_fixture_with_required_constant(declaration),
                "optional" => http_error_response_fixture_with_optional_constant(declaration),
                _ => unreachable!("test scope is fixed"),
            };
            let fixture =
                write_http_error_response_loader_fixture(&temp, &format!("{scope}-{name}"), &yaml);
            let error = hydra_core::load_api_definition(&fixture).unwrap_err();
            let rendered = format!("{error:#}");
            assert!(
                rendered.contains(&fixture.display().to_string()),
                "{scope}/{name} error must identify the definition source: {rendered}"
            );
            assert!(
                rendered.contains("const must be a string when supplied"),
                "{scope}/{name} error must identify const: {rendered}"
            );
            assert!(
                rendered.contains(&format!(
                    "operation read_events HTTP error response rate_limited field {field_name}"
                )),
                "{scope}/{name} error must identify the operation, response, and field: {rendered}"
            );
        }
    }

    let optional_string = write_http_error_response_loader_fixture(
        &temp,
        "optional-string",
        &http_error_response_fixture_with_optional_constant("fixed"),
    );
    let error = hydra_core::load_api_definition(&optional_string)
        .expect_err("optional string constants remain invalid by contract");
    let rendered = format!("{error:#}");
    assert!(
        rendered.contains(&optional_string.display().to_string()),
        "optional string error must identify the definition source: {rendered}"
    );
    assert!(rendered.contains(
        "operation read_events HTTP error response rate_limited field retry_hint declares const but is optional"
    ));
}

#[test]
fn http_error_response_validation_rejects_ambiguous_or_malformed_declarations() {
    let mut definition = http_error_responses_definition();
    definition.operations[0].http_error_responses[0].status = 399;
    assert!(hydra_core::validate::validate_definition(&definition).is_err());

    let mut definition = http_error_responses_definition();
    definition.operations[0].http_error_responses[0].status = 600;
    assert!(hydra_core::validate::validate_definition(&definition).is_err());

    let mut definition = http_error_responses_definition();
    definition.operations[0].http_error_responses[0].fields[2].constant = Some("never".into());
    let error = hydra_core::validate::validate_definition(&definition)
        .expect_err("optional constants must be rejected");
    assert!(
        error
            .to_string()
            .contains("constants require required: true")
    );

    let mut definition = http_error_responses_definition();
    let duplicate = definition.operations[0].http_error_responses[0].clone();
    definition.operations[0]
        .http_error_responses
        .push(duplicate);
    assert!(hydra_core::validate::validate_definition(&definition).is_err());

    let mut definition = http_error_responses_definition();
    definition.operations[1].http_error_responses[0].name = "a_b".into();
    definition.operations[1].http_error_responses[1].name = "a__b".into();
    let error = hydra_core::validate::validate_definition(&definition)
        .expect_err("emitted PascalCase response types must not collide");
    assert!(
        error
            .to_string()
            .contains("collide after generated type casing")
    );

    let mut definition = http_error_responses_definition();
    definition.operations[0].surfaces = Some(vec![hydra_core::Surface::Cli]);
    let error = hydra_core::validate::validate_definition(&definition)
        .expect_err("HTTP errors without HTTP generation must fail");
    assert!(
        error
            .to_string()
            .contains("does not generate the HTTP surface")
    );

    let mut definition = http_error_responses_definition();
    let mut colliding_operation = definition.operations[0].clone();
    colliding_operation.name = "read_events_http_errors".into();
    colliding_operation.path = "/other-events".into();
    colliding_operation.http_error_responses.clear();
    definition.operations.push(colliding_operation);
    let error = hydra_core::validate::validate_definition(&definition)
        .expect_err("error module must not collide with a generated handler");
    assert!(
        error
            .to_string()
            .contains("collides with an existing generated HTTP item")
    );

    let mut definition = http_error_responses_definition();
    let mut same_status = definition.operations[0].http_error_responses[0].clone();
    same_status.name = "another_invalid_cursor".into();
    definition.operations[0]
        .http_error_responses
        .push(same_status);
    hydra_core::validate::validate_definition(&definition)
        .expect("differently named errors may intentionally share a status");
}

#[test]
fn http_error_response_yaml_rejects_unknown_keys_and_unsupported_types() {
    let unknown_key = r"
operations:
  - name: status
    description: Read status.
    method: GET
    path: /status
    read: true
    output_type: Status
    parameters: []
    http_error_responses:
      - name: unavailable
        status: 503
        fields:
          - name: error
            type: string
            required: true
            const: unavailable
            unexpected: rejected
";
    assert!(
        serde_yaml::from_str::<ApiDefinition>(unknown_key).is_err(),
        "new HTTP-error types must reject unknown YAML keys"
    );

    let unsupported_type = r"
operations:
  - name: status
    description: Read status.
    method: GET
    path: /status
    read: true
    output_type: Status
    parameters: []
    http_error_responses:
      - name: unavailable
        status: 503
        fields:
          - name: retry_after
            type: integer
            required: true
";
    assert!(
        serde_yaml::from_str::<ApiDefinition>(unsupported_type).is_err(),
        "v1 error fields support only declared string values"
    );
}

fn lockfile_package_version(lock_text: &str, package: &str) -> String {
    let needle = format!("name = \"{package}\"");
    let mut lines = lock_text.lines().map(str::trim);
    while let Some(line) = lines.next() {
        if line != needle {
            continue;
        }
        for candidate in lines.by_ref() {
            if candidate == "[[package]]" {
                break;
            }
            if let Some(version) = candidate.strip_prefix("version = ") {
                return version.replace('"', "");
            }
        }
    }
    panic!("workspace lockfile has no {package} entry");
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LockedPackage {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
}

fn lockfile_packages(lock_text: &str) -> Vec<LockedPackage> {
    let mut packages = Vec::new();
    let mut current: Option<LockedPackage> = None;
    for line in lock_text.lines().map(str::trim) {
        if line == "[[package]]" {
            if let Some(package) = current.take() {
                packages.push(package);
            }
            current = Some(LockedPackage {
                name: String::new(),
                version: String::new(),
                source: None,
                checksum: None,
            });
            continue;
        }
        let Some(package) = current.as_mut() else {
            continue;
        };
        if let Some(value) = line.strip_prefix("name = ") {
            value.trim_matches('"').clone_into(&mut package.name);
        } else if let Some(value) = line.strip_prefix("version = ") {
            value.trim_matches('"').clone_into(&mut package.version);
        } else if let Some(value) = line.strip_prefix("source = ") {
            package.source = Some(value.trim_matches('"').to_owned());
        } else if let Some(value) = line.strip_prefix("checksum = ") {
            package.checksum = Some(value.trim_matches('"').to_owned());
        }
    }
    if let Some(package) = current {
        packages.push(package);
    }
    packages
}

/// Seed the scratch consumer lockfile from the workspace lock. Cargo prunes
/// packages that are not in this manifest's dependency graph (offline) before
/// the compile check runs with `--locked`, so the nested resolution can never
/// select a different registry record than the workspace lock carries.
fn raw_response_scratch_lock(name: &str, workspace_lock: &str) -> String {
    let root = format!(
        "[[package]]\nname = \"{name}\"\nversion = \"0.0.0\"\ndependencies = [\n \"axum\",\n \"serde_json\",\n]\n\n"
    );
    match workspace_lock.split_once("\n\n[[package]]") {
        Some((header, packages)) => format!("{header}\n\n{root}[[package]]{packages}"),
        None => panic!("workspace lockfile contains no package records"),
    }
}

fn host_triple() -> String {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let output = std::process::Command::new(rustc)
        .arg("-vV")
        .output()
        .expect("spawn rustc -vV for the host target triple");
    assert!(output.status.success(), "rustc -vV must succeed");
    let version = String::from_utf8_lossy(&output.stdout);
    version
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .map(str::to_owned)
        .expect("rustc -vV must report the host target triple")
}

fn normalize_scratch_lock(crate_dir: &Path) {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let host = host_triple();
    let output = std::process::Command::new(cargo)
        .args([
            "metadata",
            "--offline",
            "--format-version",
            "1",
            "--filter-platform",
            &host,
        ])
        .arg("--manifest-path")
        .arg(crate_dir.join("Cargo.toml"))
        .env("CARGO_NET_OFFLINE", "true")
        .output()
        .expect("spawn cargo metadata for raw-response scratch consumer");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        output.status.success(),
        "raw-response scratch lockfile normalization must succeed offline:\n{log}"
    );
}

fn assert_scratch_lock_is_workspace_pinned(crate_dir: &Path, workspace_lock: &str) {
    let scratch_lock =
        fs::read_to_string(crate_dir.join("Cargo.lock")).expect("read generated scratch lockfile");
    let workspace: BTreeMap<(String, String), LockedPackage> = lockfile_packages(workspace_lock)
        .into_iter()
        .map(|package| ((package.name.clone(), package.version.clone()), package))
        .collect();
    for package in lockfile_packages(&scratch_lock) {
        let Some(source) = package.source.as_deref() else {
            continue;
        };
        let key = (package.name.clone(), package.version.clone());
        let workspace_package = workspace.get(&key).unwrap_or_else(|| {
            panic!(
                "scratch lockfile selected {} {} which is absent from the workspace lock",
                package.name, package.version
            )
        });
        assert_eq!(
            workspace_package.source.as_deref(),
            Some(source),
            "scratch lockfile source drift for {} {}",
            package.name,
            package.version
        );
        assert_eq!(
            workspace_package.checksum, package.checksum,
            "scratch lockfile checksum drift for {} {}",
            package.name, package.version
        );
    }
}

/// Materialize a scratch consumer crate that includes the committed generated
/// raw-response module and binds a dispatcher with the requested return type.
fn raw_response_consumer_scratch(
    name: &str,
    dispatch_return_type: &str,
    dispatch_body: &str,
) -> PathBuf {
    let scratch_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("raw-response-compile-tests");
    fs::create_dir_all(&scratch_root).expect("create raw-response compile-test root");
    let crate_dir = scratch_root.join(name);
    let src_dir = crate_dir.join("src");
    fs::create_dir_all(&src_dir).expect("create scratch consumer src dir");
    fs::write(
        src_dir.join("http.rs"),
        include_str!("fixtures/raw-http-response/generated/http.rs"),
    )
    .expect("copy committed generated fixture into scratch consumer");

    let lock_text = include_str!("../../../Cargo.lock");
    let manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\naxum = \"{}\"\nserde_json = \"{}\"\n\n[workspace]\n",
        lockfile_package_version(lock_text, "axum"),
        lockfile_package_version(lock_text, "serde_json"),
    );
    fs::write(crate_dir.join("Cargo.toml"), manifest).expect("write scratch consumer manifest");

    let lib_rs = format!(
        "#[derive(Clone, Default)]\npub struct RawResponseFixtureState;\n\n\
         pub mod generated_http {{\n    include!(\"http.rs\");\n}}\n\n\
         #[allow(clippy::unused_async)]\n\
         pub async fn raw_response_dispatch(\n    \
         _state: &RawResponseFixtureState,\n    \
         _operation: &str,\n    \
         _input: generated_http::GeneratedOperationInput,\n) -> {dispatch_return_type} {{\n    \
         {dispatch_body}\n}}\n\n\
         pub fn build_router() -> axum::Router {{\n    \
         generated_http::generated_router().with_state(RawResponseFixtureState)\n}}\n"
    );
    fs::write(src_dir.join("lib.rs"), lib_rs).expect("write scratch consumer lib.rs");

    let workspace_lock = include_str!("../../../Cargo.lock");
    fs::write(
        crate_dir.join("Cargo.lock"),
        raw_response_scratch_lock(name, workspace_lock),
    )
    .expect("seed scratch consumer lockfile from the workspace lock");
    normalize_scratch_lock(&crate_dir);
    assert_scratch_lock_is_workspace_pinned(&crate_dir, workspace_lock);
    crate_dir
}

fn run_raw_response_scratch_check(crate_dir: &Path) -> (bool, String) {
    let shared_target = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("raw-response-compile-tests")
        .join("target");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let output = std::process::Command::new(cargo)
        .args(["check", "--offline", "--locked"])
        .arg("--manifest-path")
        .arg(crate_dir.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", shared_target)
        .env("CARGO_NET_OFFLINE", "true")
        .output()
        .expect("spawn nested cargo check for raw-response consumer");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    (output.status.success(), log)
}

fn check_raw_response_consumer(
    name: &str,
    dispatch_return_type: &str,
    dispatch_body: &str,
) -> (bool, String) {
    let crate_dir = raw_response_consumer_scratch(name, dispatch_return_type, dispatch_body);
    assert!(
        crate_dir.join("Cargo.lock").is_file(),
        "raw-response scratch consumer must carry the generated lockfile"
    );
    run_raw_response_scratch_check(&crate_dir)
}

#[test]
fn raw_response_generated_binding_is_annotated_as_finite_bytes() {
    let artifacts = generate_all(
        &raw_response_fixture_definition(),
        &raw_response_fixture_config(),
    );
    assert!(
        artifacts.http_rs.contains("let response_body: Vec<u8> = "),
        "generated raw-response handler must type-annotate its dispatch binding as Vec<u8>"
    );
}

#[test]
fn compiled_raw_response_consumer_rejects_body_dispatch_and_accepts_finite_bytes() {
    let (control_ok, control_log) =
        check_raw_response_consumer("raw-response-control", "Vec<u8>", "Vec::new()");
    assert!(
        control_ok,
        "finite Vec<u8> raw-response consumer must compile:\n{control_log}"
    );

    let (violation_ok, violation_log) = check_raw_response_consumer(
        "raw-response-body-dispatch-rejected",
        "axum::body::Body",
        "unreachable!(\"streaming dispatchers must be rejected at compile time\")",
    );
    assert!(
        !violation_ok,
        "a Body-returning raw-response dispatcher must fail to compile:\n{violation_log}"
    );
    assert!(
        violation_log.contains("E0308"),
        "rejection must be a type mismatch at the generated binding:\n{violation_log}"
    );
}

#[test]
fn raw_response_scratch_check_fails_closed_without_lockfile() {
    let crate_dir =
        raw_response_consumer_scratch("raw-response-missing-lock", "Vec<u8>", "Vec::new()");
    fs::remove_file(crate_dir.join("Cargo.lock")).expect("remove generated scratch lockfile");
    let (ok, log) = run_raw_response_scratch_check(&crate_dir);
    assert!(
        !ok,
        "scratch check without a generated lockfile must fail closed:\n{log}"
    );
    assert!(
        log.contains("lock file") || log.contains("Cargo.lock") || log.contains("offline"),
        "fail-closed scratch check must report an offline resolution failure:\n{log}"
    );
}

// ── declared operation response schemas (HYDRA-46) ─────────────────────────

const DECLARED_MODELS_DEFINITION: &str = r##"
models:
  Contact:
    type: object
    required: [id, display_name, metadata]
    properties:
      id: { type: string, format: uuid }
      provider_instance: { type: string }
      display_name: { type: [string, "null"] }
      metadata: {}
  Status:
    type: string
    enum: [active, archived]
  Thread:
    type: object
    required: [id, title, status, participants, metadata]
    properties:
      id: { type: string }
      title: { type: [string, "null"] }
      nickname: { type: [string, "null"] }
      status: { $ref: "#/models/Status" }
      participants:
        type: array
        items: { $ref: "#/models/Contact" }
      tags:
        type: object
        additionalProperties: true
      extra:
        type: object
        properties:
          note: { type: string }
      extra_map:
        type: object
        additionalProperties: true
        properties:
          label: { type: string }
      linked: { $ref: "#/models/Thread" }
      metadata: {}
  ThreadList:
    type: array
    items: { $ref: "#/models/Thread" }
  ThreadPage:
    type: object
    required: [items, next_cursor, status]
    properties:
      items:
        type: array
        items: { $ref: "#/models/Thread" }
      next_cursor: { type: [string, "null"] }
      status: { $ref: "#/models/Status" }
operations:
  - name: list_threads
    description: List threads.
    method: GET
    path: /threads
    read: true
    output_type: Vec<Thread>
    output_schema: ThreadList
    parameters: []
  - name: page_threads
    description: Read one retained page of threads.
    method: GET
    path: /threads/page
    read: true
    output_type: RetainedPage<Thread>
    output_schema: ThreadPage
    parameters: []
  - name: watch_threads
    description: Stream thread events.
    method: GET
    path: /threads/events
    read: true
    output_type: Thread
    output_schema: Thread
    parameters: []
    delivery: sse
    surfaces: [http, ts_client]
  - name: list_audit
    description: List audit entries without a declared schema.
    method: GET
    path: /audit
    read: true
    output_type: Vec<AuditEntry>
    parameters: []
  - name: delete_thread
    description: Delete a thread.
    method: POST
    path: /threads/{thread_id}/delete
    read: false
    output_type: "()"
    parameters:
      - name: thread_id
        description: Thread id.
        type: string
        required: true
        location: path
"##;

fn declared_models_definition() -> ApiDefinition {
    serde_yaml::from_str(DECLARED_MODELS_DEFINITION).expect("declared-model definition parses")
}

fn declared_models_config() -> GenerateConfig {
    serde_yaml::from_str(
        "http_dispatch_fn: super::dispatch\nhttp_state_type: crate::State\ndescribe:\n  cli: true\n",
    )
    .expect("declared-model generation config parses")
}

#[test]
fn declared_models_project_into_contract() {
    let definition = declared_models_definition();
    hydra_core::validate::validate_definition(&definition)
        .expect("declared-model definition validates");
    let artifacts = generate_all(&definition, &declared_models_config());

    let contract: serde_json::Value =
        serde_json::from_str(artifacts.contract_json.as_deref().unwrap()).unwrap();
    let model_names: Vec<&str> = contract["models"]
        .as_object()
        .expect("models object present")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        model_names,
        ["Contact", "Status", "Thread", "ThreadList", "ThreadPage"]
    );
    assert_eq!(
        contract["models"]["Thread"]["additionalProperties"],
        serde_json::json!(false),
        "object closure must be emitted explicitly"
    );
    let linked_ref = contract["models"]["Thread"]["properties"]["linked"]["$ref"]
        .as_str()
        .expect("declared $ref string");
    let linked_target = linked_ref
        .strip_prefix("#/models/")
        .expect("$ref targets the models map");
    assert!(
        contract["models"].get(linked_target).is_some(),
        "contract $ref must resolve inside the contract document"
    );
    let operations = contract["operations"].as_array().unwrap();
    let list_threads = operations
        .iter()
        .find(|operation| operation["name"] == "list_threads")
        .unwrap();
    assert_eq!(list_threads["output_schema"], "ThreadList");
    let page_threads = operations
        .iter()
        .find(|operation| operation["name"] == "page_threads")
        .unwrap();
    assert_eq!(page_threads["output_schema"], "ThreadPage");
    let delete_thread = operations
        .iter()
        .find(|operation| operation["name"] == "delete_thread")
        .unwrap();
    assert!(
        delete_thread.get("output_schema").is_none(),
        "an undeclared operation must not gain an output_schema key"
    );
}

#[test]
fn declared_models_project_into_mcp_output_schema() {
    let definition = declared_models_definition();
    hydra_core::validate::validate_definition(&definition)
        .expect("declared-model definition validates");
    let artifacts = generate_all(&definition, &declared_models_config());
    let mcp: serde_json::Value = serde_json::from_str(&artifacts.mcp_json).unwrap();
    let tools = mcp["tools"].as_array().unwrap();
    let thread_tool = tools
        .iter()
        .find(|tool| tool["name"] == "list_threads")
        .unwrap();
    let schema = &thread_tool["outputSchema"];
    assert_eq!(
        schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(schema["$ref"], "#/$defs/ThreadList");
    let defs = schema["$defs"].as_object().expect("$defs object");
    let def_names: Vec<&str> = defs.keys().map(String::as_str).collect();
    assert_eq!(def_names, ["Contact", "Status", "Thread", "ThreadList"]);
    assert_eq!(
        defs["Thread"]["properties"]["status"]["$ref"],
        "#/$defs/Status"
    );
    assert_eq!(
        defs["Thread"]["properties"]["participants"]["items"]["$ref"],
        "#/$defs/Contact"
    );
    assert_eq!(defs["ThreadList"]["items"]["$ref"], "#/$defs/Thread");
    assert_eq!(defs["Thread"]["additionalProperties"], false);
    assert_eq!(defs["Contact"]["additionalProperties"], false);
    let page_tool = tools
        .iter()
        .find(|tool| tool["name"] == "page_threads")
        .unwrap();
    let page_schema = &page_tool["outputSchema"];
    assert_eq!(page_schema["$ref"], "#/$defs/ThreadPage");
    let page_defs = page_schema["$defs"].as_object().unwrap();
    let page_def_names: Vec<&str> = page_defs.keys().map(String::as_str).collect();
    assert_eq!(
        page_def_names,
        ["Contact", "Status", "Thread", "ThreadPage"],
        "wrapper composition must embed the full sorted reference closure"
    );
    assert_eq!(
        page_defs["ThreadPage"]["properties"]["items"]["items"]["$ref"],
        "#/$defs/Thread"
    );
    let audit_tool = tools
        .iter()
        .find(|tool| tool["name"] == "list_audit")
        .unwrap();
    assert!(
        audit_tool.get("outputSchema").is_none(),
        "an undeclared unary tool must stay byte-identical"
    );
    assert!(
        !artifacts.mcp_json.contains("watch_threads"),
        "SSE operations stay excluded from MCP"
    );
}

const SINGLE_MODEL_ROOTS_DEFINITION: &str = r##"
models:
  Item:
    type: object
    required: [name]
    properties:
      name: { type: string }
  Node:
    type: object
    required: [name, children]
    properties:
      name: { type: string }
      children:
        type: array
        items: { $ref: "#/models/Node" }
operations:
  - name: get_item
    description: Read one item.
    method: GET
    path: /item
    read: true
    output_type: Item
    output_schema: Item
    parameters: []
  - name: get_tree
    description: Read one tree.
    method: GET
    path: /tree
    read: true
    output_type: Node
    output_schema: Node
    parameters: []
"##;

#[test]
fn declared_models_mcp_output_schema_handles_single_model_roots() {
    let definition: ApiDefinition = serde_yaml::from_str(SINGLE_MODEL_ROOTS_DEFINITION)
        .expect("single-model-root definition parses");
    hydra_core::validate::validate_definition(&definition)
        .expect("single-model-root definition validates");
    let artifacts = generate_all(&definition, &declared_models_config());
    let mcp: serde_json::Value = serde_json::from_str(&artifacts.mcp_json).unwrap();
    let tools = mcp["tools"].as_array().unwrap();

    let item_schema = &tools
        .iter()
        .find(|tool| tool["name"] == "get_item")
        .expect("get_item tool")["outputSchema"];
    assert!(
        item_schema.get("$ref").is_none() && item_schema.get("$defs").is_none(),
        "a single model with no references must stay inline: {item_schema}"
    );
    assert_eq!(item_schema["type"], "object");
    assert_eq!(item_schema["properties"]["name"]["type"], "string");
    assert_eq!(item_schema["additionalProperties"], false);
    assert_eq!(
        item_schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );

    let node_schema = &tools
        .iter()
        .find(|tool| tool["name"] == "get_tree")
        .expect("get_tree tool")["outputSchema"];
    assert_eq!(
        node_schema["$ref"], "#/$defs/Node",
        "a self-recursive root must use the root $ref + $defs form: {node_schema}"
    );
    let defs = node_schema["$defs"]
        .as_object()
        .expect("self-recursive root must carry $defs");
    let def_names: Vec<&str> = defs.keys().map(String::as_str).collect();
    assert_eq!(def_names, ["Node"]);
    assert_eq!(
        defs["Node"]["properties"]["children"]["items"]["$ref"], "#/$defs/Node",
        "the self-reference must resolve inside $defs"
    );
    assert_eq!(defs["Node"]["additionalProperties"], false);
    assert!(
        node_schema.get("properties").is_none(),
        "the root schema must move under $defs rather than stay inline"
    );
}

#[test]
fn declared_models_project_named_typescript_declarations() {
    let definition = declared_models_definition();
    hydra_core::validate::validate_definition(&definition).unwrap();
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    let ts = &artifacts.ts_client_ts;

    let contact = ts
        .find("export interface Contact {")
        .expect("Contact interface");
    let status = ts
        .find("export type Status = \"active\" | \"archived\";")
        .expect("Status union");
    let thread = ts
        .find("export interface Thread {")
        .expect("Thread interface");
    let list = ts
        .find("export type ThreadList = Thread[];")
        .expect("ThreadList alias");
    let page = ts
        .find("export interface ThreadPage {")
        .expect("ThreadPage interface");
    assert!(contact < status && status < thread && thread < list && list < page);
    assert!(ts.contains("provider_instance?: string;"));
    assert!(ts.contains("display_name: string | null;"));
    assert!(ts.contains("metadata: JsonValue;"));
    assert!(ts.contains("nickname?: string | null;"));
    assert!(ts.contains("linked?: Thread;"));
    assert!(ts.contains("tags?: { [key: string]: JsonValue };"));
    assert!(ts.contains("extra?: { note?: string };"));
    assert!(ts.contains("extra_map?: { label?: string; [key: string]: unknown };"));
    assert!(ts.contains("export type ListThreadsResult = ThreadList;"));
    assert!(ts.contains("export type PageThreadsResult = ThreadPage;"));
    assert!(ts.contains("export type WatchThreadsEvent = Thread;"));
    assert!(ts.contains("AsyncIterable<SseFrame>"));
    assert!(ts.contains("export type AuditEntry = Record<string, unknown>;"));
    assert!(
        !ts.contains("export type Thread = Record<string, unknown>;"),
        "a declared model must replace the opaque alias"
    );
    assert!(
        !ts.contains("export type ThreadList = Record<string, unknown>;"),
        "a declared array model must not stay opaque"
    );
}

#[test]
fn declared_models_generation_is_byte_deterministic() {
    let definition = declared_models_definition();
    let config = declared_models_config();
    let first = generate_all(&definition, &config);
    let second = generate_all(&definition, &config);
    assert_eq!(first.cli_rs, second.cli_rs);
    assert_eq!(first.http_rs, second.http_rs);
    assert_eq!(first.mcp_json, second.mcp_json);
    assert_eq!(first.ts_client_ts, second.ts_client_ts);
    assert_eq!(first.contract_json, second.contract_json);

    let temp = tempfile::tempdir().unwrap();
    let first_dir = temp.path().join("first");
    let second_dir = temp.path().join("second");
    write_generated(&first_dir, &first).unwrap();
    write_generated(&second_dir, &second).unwrap();
    for artifact in [
        "cli.rs",
        "http.rs",
        "mcp.json",
        "ts-client/index.ts",
        "contract.json",
    ] {
        assert_eq!(
            fs::read(first_dir.join(artifact)).unwrap(),
            fs::read(second_dir.join(artifact)).unwrap(),
            "two writes differ for {artifact}"
        );
    }
}

#[test]
fn empty_models_declaration_keeps_existing_artifacts_byte_identical() {
    let without = r"
operations:
  - name: list_items
    description: List items.
    method: GET
    path: /items
    read: true
    output_type: Vec<Item>
    parameters:
      - name: limit
        description: Max items.
        type: u32
        required: false
        location: query
";
    let with = format!("models: {{}}\n{without}");
    let without_models: ApiDefinition = serde_yaml::from_str(without).unwrap();
    let with_models: ApiDefinition = serde_yaml::from_str(&with).unwrap();
    hydra_core::validate::validate_definition(&with_models).unwrap();
    let with_models = generate_all(&with_models, &GenerateConfig::default());
    let without_models = generate_all(&without_models, &GenerateConfig::default());
    assert_eq!(with_models.cli_rs, without_models.cli_rs);
    assert_eq!(with_models.http_rs, without_models.http_rs);
    assert_eq!(with_models.mcp_json, without_models.mcp_json);
    assert_eq!(with_models.ts_client_ts, without_models.ts_client_ts);
    assert_eq!(with_models.contract_json, without_models.contract_json);
}

#[test]
fn declared_model_name_cannot_shadow_configured_client_class() {
    let definition: ApiDefinition = serde_yaml::from_str(
        "models:\n  HydraClient: { type: string }\noperations:\n  - name: list_items\n    description: List items.\n    method: GET\n    path: /items\n    read: true\n    output_type: Vec<Item>\n    parameters: []\n",
    )
    .unwrap();
    hydra_core::validate::validate_definition(&definition).unwrap();
    let error = validate_generation(&definition, &GenerateConfig::default())
        .expect_err("model name colliding with the client class must be rejected");
    assert!(
        error.to_string().contains(
            "model HydraClient collides with the configured TypeScript client class name"
        ),
        "unexpected diagnostic: {error}"
    );
}
