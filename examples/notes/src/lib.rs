//! Notes example: the handwritten part of a hydra project.
//!
//! Everything here is ordinary Rust — a store, an operation dispatcher, and
//! thin surface binaries. The generated surfaces (committed under
//! `generated/`) route CLI args, HTTP requests, and MCP tool calls into the
//! same `execute_operation` dispatch. Regenerate with
//! `cargo run -p hydra-codegen -- write` from the workspace root.

use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use axum::{
    Router,
    http::StatusCode,
    response::{
        IntoResponse,
        sse::{Event, Sse},
    },
    routing::get,
};
use clap::Parser;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod generated {
    include!("../generated/http.rs");
}

pub mod generated_cli {
    include!("../generated/cli.rs");
}

/// Constant path to generated MCP tool schemas.
pub const GENERATED_MCP_JSON: &str = include_str!("../generated/mcp.json");

/// A note in the store.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Note {
    /// Stable note id.
    pub id: String,
    /// Note title.
    pub title: String,
    /// Note body.
    pub body: String,
}

/// Current state of the note store.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StatsStatus {
    /// The store contains at least one note.
    Ready,
    /// The store is empty.
    Empty,
}

/// Aggregate stats about the store.
///
/// This is a real serialized domain value: the truth test in
/// `tests/truth.rs` validates `serde_json::to_value(Stats)`, not a
/// hand-written literal, against the declared `Stats` model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Stats {
    /// Total number of notes.
    pub count: u32,
    /// Total characters across all bodies.
    pub chars: u64,
    /// Current store status.
    pub status: StatsStatus,
    /// Last compaction time; serialized as null when never compacted.
    pub last_compacted_at: Option<String>,
    /// Whether the answer came from cache; omitted when not cached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_hit: Option<bool>,
    /// Free-form consumer metadata.
    pub metadata: Value,
}

/// Shared application state.
#[derive(Clone, Default)]
pub struct AppState {
    notes: Arc<Mutex<Vec<Note>>>,
    dispatch_calls: Arc<AtomicUsize>,
}

impl AppState {
    /// Seed the store with fixture notes.
    #[must_use]
    pub fn with_fixtures() -> Self {
        let state = Self::default();
        state.notes.lock().expect("notes lock").extend([
            Note {
                id: "n1".into(),
                title: "hello hydra".into(),
                body: "first fixture note".into(),
            },
            Note {
                id: "n2".into(),
                title: "spike followup".into(),
                body: "extract the codegen".into(),
            },
        ]);
        state
    }

    /// Number of HTTP dispatch functions entered so far (fixture test spy).
    #[must_use]
    pub fn dispatch_calls(&self) -> usize {
        self.dispatch_calls.load(Ordering::SeqCst)
    }

    fn record_dispatch(&self) {
        self.dispatch_calls.fetch_add(1, Ordering::SeqCst);
    }
}

/// Typed operation error carrying an HTTP status, so every surface reports
/// the same status/message pair.
#[derive(Debug)]
pub struct OperationError {
    /// HTTP status for the HTTP surface.
    pub status: StatusCode,
    /// Human-readable message used on all surfaces.
    pub message: String,
}

impl std::fmt::Display for OperationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for OperationError {}

/// Consumer-owned typed request context for the opt-in HTTP seam.
///
/// Extracted from request parts only; never from a public JSON body, an
/// operation name, a path shape, shared application state, task-local/global
/// storage or a tool manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestContext {
    /// Opaque caller credential from the `x-request-context` header.
    pub credential: String,
}

/// Consumer-owned typed rejection returned by the request-context extractor.
#[derive(Debug)]
pub struct RequestContextRejection {
    /// Rejection detail for the consumer-owned response mapping.
    pub message: String,
}

/// Extractor for the opt-in request-context seam.
///
/// Reads only explicit request parts (the `x-request-context` header). It
/// performs no body access, provider I/O or shared-state lookup.
pub fn extract_request_context(
    parts: &axum::http::request::Parts,
) -> Result<RequestContext, RequestContextRejection> {
    let credential = parts
        .headers
        .get("x-request-context")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| RequestContextRejection {
            message: "missing x-request-context".to_string(),
        })?;
    Ok(RequestContext {
        credential: credential.to_string(),
    })
}

/// Map the typed extraction rejection to an HTTP response.
///
/// The seam contract is `map_err(rejection_mapper)`, so the mapper consumes
/// the typed rejection by value.
#[must_use]
#[allow(clippy::needless_pass_by_value)]
pub fn map_request_context_rejection(
    rejection: RequestContextRejection,
) -> axum::response::Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(serde_json::json!({
            "error": "request context rejected",
            "detail": rejection.message,
        })),
    )
        .into_response()
}

/// The single dispatch every generated surface funnels through: the one
/// place operation routing lives. Returns a JSON value or a typed error; the
/// HTTP adapter below maps the error to a status code.
///
/// Kept `async` so real projects can await I/O here; the fixture store is
/// synchronous.
#[allow(clippy::unused_async)]
pub async fn execute_operation(
    state: &AppState,
    operation: &str,
    input: generated::GeneratedOperationInput,
) -> Result<Value, OperationError> {
    match operation {
        "list_notes" => {
            let limit = parse_opt_u32(input.query.get("limit"))?;
            let limit = usize::try_from(limit.unwrap_or(50).min(100_000)).unwrap_or(50);
            let notes: Vec<Note> = {
                let guard = state.notes.lock().expect("notes lock");
                guard.iter().rev().take(limit).cloned().collect()
            };
            Ok(serde_json::to_value(notes).expect("notes serialize"))
        }
        "get_note" => {
            let id = path_str(&input, "note_id")?;
            state
                .notes
                .lock()
                .expect("notes lock")
                .iter()
                .find(|n| n.id == id)
                .cloned()
                .map(|n| serde_json::to_value(n).expect("note serialize"))
                .ok_or_else(|| not_found(&format!("note not found: {id}")))
        }
        "create_note" => {
            #[derive(Deserialize)]
            struct CreateArgs {
                title: String,
                body: String,
            }
            let args: CreateArgs = serde_json::from_value(input.body)
                .map_err(|e| bad_request(&format!("invalid body: {e}")))?;
            let note = {
                let mut notes = state.notes.lock().expect("notes lock");
                let note = Note {
                    id: format!("n{}", notes.len() + 1),
                    title: args.title,
                    body: args.body,
                };
                notes.push(note.clone());
                note
            };
            Ok(serde_json::to_value(note).expect("note serialize"))
        }
        "delete_note" => {
            let id = path_str(&input, "note_id")?;
            let removed = {
                let mut notes = state.notes.lock().expect("notes lock");
                let before = notes.len();
                notes.retain(|n| n.id != id);
                before - notes.len()
            };
            if removed == 0 {
                return Err(not_found(&format!("note not found: {id}")));
            }
            Ok(Value::Null)
        }
        "annotate_note" => {
            #[derive(Deserialize)]
            struct AnnotateArgs {
                body: String,
                #[serde(default)]
                attachments: Value,
            }
            let args: AnnotateArgs = serde_json::from_value(input.body.clone())
                .map_err(|e| bad_request(&format!("invalid body: {e}")))?;
            let id = path_str(&input, "note_id")?;
            let note = state
                .notes
                .lock()
                .expect("notes lock")
                .iter_mut()
                .find(|n| n.id == id)
                .map(|note| {
                    note.body.push_str("\n[annotation] ");
                    note.body.push_str(&args.body);
                    note.clone()
                })
                .ok_or_else(|| not_found(&format!("note not found: {id}")))?;
            // Echo the decoded attachment union back, content-free summary
            // only — proving the wire shape survives all three surfaces.
            let attachments = summarize_attachments(&args.attachments)?;
            Ok(serde_json::json!({
                "note": note,
                "attachments": attachments,
            }))
        }
        "ingest_batch" => execute_ingest_batch(input.body),
        "note_stats" => Ok(serde_json::to_value(stats_for(state)).expect("stats serialize")),
        other => Err(bad_request(&format!("unknown operation: {other}"))),
    }
}

/// Build the current `Stats` domain value from the live fixture store.
fn stats_for(state: &AppState) -> Stats {
    let notes = state.notes.lock().expect("notes lock");
    let count = u32::try_from(notes.len()).unwrap_or(u32::MAX);
    Stats {
        count,
        chars: notes.iter().map(|n| n.body.chars().count() as u64).sum(),
        status: if notes.is_empty() {
            StatsStatus::Empty
        } else {
            StatsStatus::Ready
        },
        last_compacted_at: None,
        cache_hit: None,
        metadata: serde_json::json!({"source": "notes-fixture"}),
    }
}

/// CLI-only compaction job (not exposed over HTTP or MCP).
#[allow(clippy::unused_async)]
pub async fn compact_notes(state: &AppState) -> usize {
    let mut notes = state.notes.lock().expect("notes lock");
    let before = notes.len();
    notes.retain(|n| !n.body.trim().is_empty());
    before - notes.len()
}

fn path_str(
    input: &generated::GeneratedOperationInput,
    key: &str,
) -> Result<String, OperationError> {
    input
        .path
        .get(key)
        .cloned()
        .ok_or_else(|| bad_request(&format!("missing path parameter: {key}")))
}

fn parse_opt_u32(value: Option<&String>) -> Result<Option<u32>, OperationError> {
    value
        .map(|raw| {
            raw.parse()
                .map_err(|_| bad_request(&format!("invalid u32: {raw}")))
        })
        .transpose()
}

fn not_found(message: &str) -> OperationError {
    OperationError {
        status: StatusCode::NOT_FOUND,
        message: message.to_string(),
    }
}

/// Validate the closed attachment union on the body and return a
/// content-free summary: each item must be exactly inline
/// (`mime_type` + `data_base64`, optional `filename`) or stored
/// (`stored_id`); unknown or mixed fields are rejected.
fn summarize_attachments(attachments: &Value) -> Result<Vec<Value>, OperationError> {
    let Some(items) = attachments.as_array() else {
        // Absent (null) or empty — no attachments to validate.
        if attachments.is_null() {
            return Ok(Vec::new());
        }
        return Err(bad_request("attachments must be an array"));
    };
    let mut summaries = Vec::with_capacity(items.len());
    for item in items {
        let Some(object) = item.as_object() else {
            return Err(bad_request("each attachment must be an object"));
        };
        let has_inline = object.contains_key("mime_type") || object.contains_key("data_base64");
        let has_stored = object.contains_key("stored_id");
        if has_stored && has_inline {
            return Err(bad_request("attachment mixes inline and stored fields"));
        }
        let summary = if has_stored {
            if object.len() != 1 {
                return Err(bad_request("stored attachment must carry only stored_id"));
            }
            serde_json::json!({ "kind": "stored", "stored_id": object["stored_id"] })
        } else if has_inline {
            if !object.contains_key("mime_type") || !object.contains_key("data_base64") {
                return Err(bad_request(
                    "inline attachment requires mime_type and data_base64",
                ));
            }
            for key in object.keys() {
                if !matches!(key.as_str(), "mime_type" | "data_base64" | "filename") {
                    return Err(bad_request(&format!(
                        "unknown inline attachment field: {key}"
                    )));
                }
            }
            serde_json::json!({ "kind": "inline", "mime_type": object["mime_type"] })
        } else {
            return Err(bad_request("attachment must be inline or stored"));
        };
        summaries.push(summary);
    }
    Ok(summaries)
}

/// Apply the reference batch contract after every generated surface reaches
/// this single dispatch function. Persistence and idempotency stay consumer-owned.
fn execute_ingest_batch(body: Value) -> Result<Value, OperationError> {
    #[derive(Deserialize)]
    struct IngestArgs {
        replay_key: String,
        batch_hash: String,
        events: Value,
    }
    let args: IngestArgs = serde_json::from_value(body)
        .map_err(|e| bad_request(&format!("invalid batch body: {e}")))?;
    if args.replay_key.trim().is_empty() || args.batch_hash.trim().is_empty() {
        return Err(bad_request("replay_key and batch_hash must not be blank"));
    }
    let events = normalize_batch_events(&args.events)?;
    Ok(serde_json::json!({
        "accepted": events.len(),
        "replay_key": args.replay_key,
        "batch_hash": args.batch_hash,
    }))
}

/// Normalize repeated CLI `--event <json>` values to the ordered JSON objects
/// HTTP and MCP callers pass directly in the declared batch field.
fn normalize_batch_events(events: &Value) -> Result<Vec<Value>, OperationError> {
    let Some(events) = events.as_array() else {
        return Err(bad_request("events must be a non-empty array"));
    };
    if events.is_empty() {
        return Err(bad_request("events must be a non-empty array"));
    }

    let mut normalized = Vec::with_capacity(events.len());
    for event in events {
        let event = match event {
            Value::String(raw) => serde_json::from_str(raw)
                .map_err(|e| bad_request(&format!("--event must be JSON: {e}")))?,
            event => event.clone(),
        };
        if !event.is_object() {
            return Err(bad_request("each event must be a JSON object"));
        }
        normalized.push(event);
    }
    Ok(normalized)
}

fn bad_request(message: &str) -> OperationError {
    OperationError {
        status: StatusCode::BAD_REQUEST,
        message: message.to_string(),
    }
}

/// HTTP adapter: run the operation and map typed errors to status codes.
/// This is the shape generated handlers call into.
///
/// `context` is the separately typed request-context argument declared by the
/// opt-in seam; it is `None` for operations that did not opt in. The fixture
/// echoes the resolved credential in `x-request-context` so tests can observe
/// which per-request context a handler saw.
pub async fn execute_operation_http(
    state: &AppState,
    operation: &str,
    input: generated::GeneratedOperationInput,
    context: Option<&RequestContext>,
) -> axum::response::Response {
    state.record_dispatch();
    let mut response = match execute_operation(state, operation, input).await {
        Ok(value) => axum::Json(value).into_response(),
        Err(err) => (
            err.status,
            axum::Json(serde_json::json!({ "error": err.message })),
        )
            .into_response(),
    };
    if let Some(context) = context
        && let Ok(value) = axum::http::HeaderValue::from_str(&context.credential)
    {
        response.headers_mut().insert("x-request-context", value);
    }
    response
}

/// HTTP adapter for raw-request operations: the wire bytes and headers
/// arrive untouched, so signature verification over the exact received
/// representation is possible.
///
/// This example echoes them back as JSON. The seam argument follows the same
/// shape as the unary adapter; `echo_raw` does not opt in, so it is `None`.
#[allow(clippy::unused_async)]
pub async fn execute_operation_raw_http(
    state: &AppState,
    operation: &str,
    input: generated::GeneratedRawOperationInput,
    context: Option<&RequestContext>,
) -> axum::response::Response {
    match operation {
        "echo_raw" => {
            state.record_dispatch();
            axum::Json(serde_json::json!({
                "bytes": input.raw_body,
                "bytes_len": input.raw_body.len(),
                "headers": input.headers,
            }))
            .into_response()
        }
        _ => {
            execute_operation_http(
                state,
                operation,
                generated::GeneratedOperationInput {
                    path: input.path,
                    query: input.query,
                    body: Value::Null,
                },
                context,
            )
            .await
        }
    }
}

// ── Surface wiring ────────────────────────────────────────────────────────

/// Bind the consumer-owned handler for Hydra's generated `subscribe_events`
/// SSE hook. The finite fixture stream is synthetic and does not use the
/// shared unary operation dispatcher.
pub fn bind_runtime_sse_subscribe_events(router: Router<AppState>) -> Router<AppState> {
    router.route("/events/stream", get(runtime_sse_subscribe_events))
}

async fn runtime_sse_subscribe_events(
    axum::extract::Query(query): axum::extract::Query<std::collections::BTreeMap<String, String>>,
) -> axum::response::Response {
    let input_names = generated::declared_input_names("subscribe_events")
        .expect("generated subscribe_events input names");
    if let Some(response) = generated::reject_undeclared_query(&input_names, &query) {
        return response;
    }
    let events: [Result<Event, Infallible>; 2] = [
        Ok(Event::default()
            .event("note.created")
            .data(r#"{"id":"n1"}"#)),
        Ok(Event::default()
            .event("note.updated")
            .data(r#"{"id":"n1","title":"fixture"}"#)),
    ];
    Sse::new(futures_util::stream::iter(events)).into_response()
}

/// Build the full HTTP router for the notes service.
pub fn http_router(state: AppState) -> Router {
    generated::bind_subscribe_events(generated::generated_router()).with_state(state)
}

/// HTTP entry: `notes-http` serves on 127.0.0.1:8941.
pub async fn run_http() -> anyhow::Result<()> {
    let app = http_router(AppState::with_fixtures());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:8941").await?;
    println!("listening on http://127.0.0.1:8941");
    axum::serve(listener, app).await?;
    Ok(())
}

/// CLI entry: parse args, dispatch through the same operation path.
pub async fn run_cli() -> anyhow::Result<()> {
    #[derive(Parser)]
    #[command(name = "notes")]
    struct Cli {
        #[command(subcommand)]
        command: generated_cli::GeneratedCommand,
    }

    let cli = Cli::parse();
    let state = AppState::with_fixtures();

    if let Some(exit_code) = cli.command.describe() {
        std::process::exit(exit_code);
    }

    if let generated_cli::GeneratedCommand::CompactNotes(_) = cli.command {
        let removed = compact_notes(&state).await;
        println!("compacted: removed {removed} empty notes");
        return Ok(());
    }

    let operation = cli.command.operation_name();
    let params = cli.command.parameters_json();
    let input = generated::GeneratedOperationInput {
        path: params
            .as_object()
            .map_or_else(std::collections::BTreeMap::new, |o| {
                o.iter()
                    .filter(|(_, v)| v.is_string())
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                    .collect()
            }),
        query: params
            .as_object()
            .map_or_else(std::collections::BTreeMap::new, |o| {
                o.iter()
                    .filter(|(_, v)| v.is_number() || v.is_boolean())
                    .map(|(k, v)| (k.clone(), v.to_string()))
                    .collect()
            }),
        body: params.clone(),
    };

    match execute_operation(&state, operation, input).await {
        Ok(value) => {
            println!("{value}");
            Ok(())
        }
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    }
}

/// Extract the generated parameter-location table used by both MCP
/// transports. The table is emitted by Hydra; no parameter-name inference is
/// performed here.
#[must_use]
pub fn mcp_locations(tools: &Value) -> Value {
    tools
        .get("locations")
        .and_then(|locations| locations.get("tools"))
        .cloned()
        .unwrap_or_else(|| tools.get("locations").cloned().unwrap_or(Value::Null))
}

/// Adapt a generated MCP tool call to the one Notes operation dispatcher.
///
/// This function is deliberately shared by stdio and the HTTP transport so a
/// transport cannot grow a second parameter-routing implementation.
pub async fn dispatch_mcp_tool(
    state: &AppState,
    locations: &Value,
    name: String,
    args: Value,
) -> Result<Value, String> {
    let Some(args) = args.as_object() else {
        return Err("tool arguments must be an object".to_owned());
    };
    let mut path = std::collections::BTreeMap::new();
    let mut query = std::collections::BTreeMap::new();
    let mut body = Value::Null;
    let op_locations = locations
        .as_object()
        .and_then(|object| object.get(&name))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut body_map = serde_json::Map::new();
    for (key, location) in &op_locations {
        let value = args.get(key).cloned().unwrap_or(Value::Null);
        match location.as_str().unwrap_or("body") {
            "path" => {
                path.insert(key.clone(), value.as_str().unwrap_or_default().to_owned());
            }
            "query" => {
                query.insert(key.clone(), value.to_string().trim_matches('"').to_owned());
            }
            _ => {
                body_map.insert(key.clone(), value);
            }
        }
    }
    if !body_map.is_empty() {
        body = Value::Object(body_map);
    }
    let input = generated::GeneratedOperationInput { path, query, body };
    execute_operation(state, &name, input)
        .await
        .map_err(|error| error.message)
}

/// Build the Notes MCP-over-HTTP router without binding a listener.
pub fn mcp_http_router(state: AppState) -> anyhow::Result<Router> {
    let tools: Value = serde_json::from_str(GENERATED_MCP_JSON)?;
    let locations = mcp_locations(&tools);
    let config = hydra_mcp_http::ServerConfig::new(
        "notes",
        env!("CARGO_PKG_VERSION"),
        tools,
        hydra_mcp_http::OriginPolicy::RejectPresented,
    );
    let runtime = hydra_mcp_http::router(config, move |name, args| {
        let state = state.clone();
        let locations = locations.clone();
        async move { dispatch_mcp_tool(&state, &locations, name, args).await }
    })
    .map_err(|error| anyhow::anyhow!("mcp HTTP configuration error: {error}"))?;
    Ok(Router::new().nest("/mcp", runtime))
}

/// MCP entry: serve tools from generated mcp.json over stdio.
pub async fn run_mcp() -> anyhow::Result<()> {
    let tools: Value = serde_json::from_str(GENERATED_MCP_JSON)?;
    let state = AppState::with_fixtures();
    let locations = mcp_locations(&tools);

    hydra_mcp_stdio::serve(
        "notes",
        env!("CARGO_PKG_VERSION"),
        tools,
        move |name, args| {
            let state = state.clone();
            let locations = locations.clone();
            async move { dispatch_mcp_tool(&state, &locations, name, args).await }
        },
    )
    .await
    .map_err(|error| anyhow::anyhow!("mcp stdio error: {error}"))?;
    Ok(())
}

/// MCP-over-HTTP entry: bind the reference consumer to loopback and mount the
/// reusable runtime at the explicit `/mcp` path.
pub async fn run_mcp_http() -> anyhow::Result<()> {
    let app = mcp_http_router(AppState::with_fixtures())?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:8942").await?;
    println!("listening on http://127.0.0.1:8942/mcp");
    axum::serve(listener, app).await?;
    Ok(())
}
