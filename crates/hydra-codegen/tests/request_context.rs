//! Opt-in typed request-context seam (HYDRA-47): explicit operation scope,
//! consumer-owned extractor and rejection mapper, extraction from request
//! parts before the body extractor, a separate typed dispatch argument, and
//! byte-identical artifacts for every definition/config without the opt-in.

use hydra_codegen::{GenerateConfig, generate_all, validate_generation, verify_generated};
use hydra_core::ApiDefinition;

const DEFINITION: &str = r#"
operations:
  - name: list_items
    description: List items.
    method: GET
    path: /items
    read: true
    output_type: Vec<Item>
    parameters: []
  - name: create_item
    description: Create an item.
    method: POST
    path: /items
    read: false
    output_type: Item
    parameters:
      - name: title
        description: Item title.
        type: string
        required: true
        location: body
  - name: stream_events
    description: Stream events.
    method: GET
    path: /events
    read: true
    output_type: Event
    parameters: []
    delivery: sse
    surfaces: [http]
  - name: download
    description: Download exact bytes.
    method: GET
    path: /download
    read: true
    output_type: Value
    parameters: []
    surfaces: [http]
    raw_response: true
    raw_response_content_type: application/octet-stream
  - name: hook
    description: Raw webhook hook.
    method: POST
    path: /hooks
    read: false
    output_type: Value
    parameters: []
    surfaces: [http]
    raw_request: true
  - name: cli_only
    description: Internal CLI command.
    method: POST
    path: /internal
    read: false
    output_type: "()"
    parameters: []
    surfaces: [cli]
"#;

fn definition() -> ApiDefinition {
    serde_yaml::from_str(DEFINITION).expect("test definition parses")
}

fn config_with(table: &str) -> GenerateConfig {
    serde_yaml::from_str(&format!(
        "http_dispatch_fn: super::dispatch\nhttp_state_type: crate::State\n{table}"
    ))
    .expect("request-context generation config parses")
}

fn operation_config(operations: &str) -> GenerateConfig {
    config_with(&format!(
        "request_context:\n  scope: operations\n  operations: {operations}\n  \
         context_type: crate::RequestContext\n  extractor: crate::extract_request_context\n  \
         rejection_mapper: crate::map_request_context_rejection\n"
    ))
}

fn project_config() -> GenerateConfig {
    config_with(
        "request_context:\n  scope: project\n  context_type: crate::RequestContext\n  \
         extractor: crate::extract_request_context\n  \
         rejection_mapper: crate::map_request_context_rejection\n",
    )
}

/// Slice of the generated module containing one handler function.
fn handler<'a>(http: &'a str, operation: &str) -> &'a str {
    let start = http
        .find(&format!("async fn {operation}("))
        .unwrap_or_else(|| panic!("handler {operation} present"));
    let rest = &http[start..];
    let end = rest
        .find("\nasync fn ")
        .or_else(|| rest.find("\n/// "))
        .unwrap_or(rest.len());
    &rest[..end]
}

#[test]
fn request_context_is_disabled_by_default_and_rejects_unknown_fields() {
    let default = GenerateConfig::default();
    assert!(default.request_context.is_none());
    assert!(validate_generation(&definition(), &default).is_ok());

    let unknown = "http_dispatch_fn: super::dispatch\nhttp_state_type: crate::State\n\
                   request_context:\n  scope: operations\n  operations: [create_item]\n  \
                   context_type: crate::Ctx\n  extractor: crate::extract\n  \
                   rejection_mapper: crate::map\n  unknown: value\n";
    assert!(serde_yaml::from_str::<GenerateConfig>(unknown).is_err());
}

#[test]
fn request_context_table_rejects_empty_duplicate_and_contradictory_values() {
    let empty_set = config_with(
        "request_context:\n  scope: operations\n  operations: []\n  \
         context_type: crate::Ctx\n  extractor: crate::extract\n  \
         rejection_mapper: crate::map\n",
    );
    let error = empty_set
        .validate()
        .expect_err("empty operation set rejected");
    assert!(format!("{error:#}").contains("at least one operation"));

    let duplicate = config_with(
        "request_context:\n  scope: operations\n  operations: [create_item, create_item]\n  \
         context_type: crate::Ctx\n  extractor: crate::extract\n  \
         rejection_mapper: crate::map\n",
    );
    let error = duplicate
        .validate()
        .expect_err("duplicate operation rejected");
    assert!(format!("{error:#}").contains("duplicate"));

    let contradictory = config_with(
        "request_context:\n  scope: project\n  operations: [create_item]\n  \
         context_type: crate::Ctx\n  extractor: crate::extract\n  \
         rejection_mapper: crate::map\n",
    );
    let error = contradictory
        .validate()
        .expect_err("project scope with an explicit set rejected");
    assert!(format!("{error:#}").contains("must be empty"));

    let blank_context = config_with(
        "request_context:\n  scope: operations\n  operations: [create_item]\n  \
         context_type: \"  \"\n  extractor: crate::extract\n  \
         rejection_mapper: crate::map\n",
    );
    let error = blank_context
        .validate()
        .expect_err("blank context type rejected");
    assert!(format!("{error:#}").contains("context_type"));

    assert!(operation_config("[create_item]").validate().is_ok());
}

#[test]
fn generation_validation_rejects_unknown_streaming_and_raw_response_names() {
    let definition = definition();

    for (operations, fragment) in [
        ("[missing]", "not declared"),
        ("[cli_only]", "does not generate the http surface"),
        ("[stream_events]", "unary-only"),
        ("[download]", "unary-only"),
    ] {
        let error = validate_generation(&definition, &operation_config(operations))
            .expect_err("invalid request-context operation rejected");
        assert!(
            format!("{error:#}").contains(fragment),
            "{operations} carried unexpected error: {error:#}"
        );
    }

    assert!(validate_generation(&definition, &operation_config("[create_item, hook]")).is_ok());
    assert!(validate_generation(&definition, &project_config()).is_ok());

    let no_eligible: ApiDefinition = serde_yaml::from_str(
        r"
operations:
  - name: stream_events
    description: Stream events.
    method: GET
    path: /events
    read: true
    output_type: Event
    parameters: []
    delivery: sse
    surfaces: [http]
",
    )
    .expect("stream-only definition parses");
    let error = validate_generation(&no_eligible, &project_config())
        .expect_err("project scope with no unary HTTP operations rejected");
    assert!(format!("{error:#}").contains("selects no unary HTTP operations"));
}

#[test]
fn generated_http_extracts_context_before_body_and_passes_it_to_dispatch() {
    let definition = definition();
    let config = operation_config("[create_item, hook]");
    let artifacts = generate_all(&definition, &config);
    let http = &artifacts.http_rs;

    assert!(http.contains("pub struct GeneratedRequestContext(crate::RequestContext);"));
    assert!(http.contains(
        "impl axum::extract::FromRequestParts<crate::State> for GeneratedRequestContext"
    ));
    assert!(http.contains("crate::extract_request_context(parts)"));
    assert!(http.contains(".map_err(crate::map_request_context_rejection)"));

    // Opted-in unary handler: parts-only context extractor runs after the
    // other parts extractors and strictly before the JSON body extractor.
    let create = handler(http, "create_item");
    let context_at = create
        .find("context: GeneratedRequestContext")
        .expect("create_item carries the context extractor");
    let body_at = create.find("Json(body)").expect("create_item takes a body");
    assert!(
        context_at < body_at,
        "context must precede the body extractor"
    );
    assert!(create.contains("Some(&context.0),"));

    // Raw opted-in handler: context precedes the header map and raw bytes.
    let hook = handler(http, "hook");
    let hook_context = hook
        .find("context: GeneratedRequestContext")
        .expect("hook carries the context extractor");
    let hook_body = hook.find("raw_body: Bytes").expect("hook takes raw bytes");
    assert!(hook_context < hook_body);
    assert!(hook.contains("Some(&context.0),"));

    // Non-opted-in operations keep the previous handler shape and pass None.
    let list = handler(http, "list_items");
    assert!(!list.contains("GeneratedRequestContext"));
    assert!(list.contains("None,"));

    let download = handler(http, "download");
    assert!(!download.contains("GeneratedRequestContext"));
    assert!(!download.contains("None,"));

    // The seam changes only http.rs: every other artifact stays identical.
    let baseline = generate_all(&definition, &GenerateConfig::default());
    assert_eq!(artifacts.cli_rs, baseline.cli_rs);
    assert_eq!(artifacts.mcp_json, baseline.mcp_json);
    assert_eq!(artifacts.ts_client_ts, baseline.ts_client_ts);
    assert_eq!(artifacts.contract_json, baseline.contract_json);
}

#[test]
fn project_scope_applies_to_every_eligible_http_operation() {
    let definition = definition();
    let artifacts = generate_all(&definition, &project_config());
    let http = &artifacts.http_rs;

    for operation in ["list_items", "create_item", "hook"] {
        assert!(
            handler(http, operation).contains("context: GeneratedRequestContext"),
            "{operation} must opt in project-wide"
        );
    }
    assert!(!handler(http, "download").contains("GeneratedRequestContext"));
}

#[test]
fn disabled_seam_keeps_http_byte_identical_and_examples_current() {
    let definition = definition();
    let artifacts = generate_all(&definition, &GenerateConfig::default());
    assert!(!artifacts.http_rs.contains("GeneratedRequestContext"));

    // Non-opted-in committed examples must still verify byte-for-byte. This
    // is the byte-identity proof for consumers that never set the table.
    let root = env!("CARGO_MANIFEST_DIR");
    for example in ["security-scan", "ts-client"] {
        let config: GenerateConfig = serde_yaml::from_str(
            &std::fs::read_to_string(format!("{root}/../../examples/{example}/hydra.yaml"))
                .expect("example hydra.yaml readable"),
        )
        .expect("example hydra.yaml parses");
        verify_generated(
            format!("{root}/../../examples/{example}/api/operations.yaml"),
            format!("{root}/../../examples/{example}/generated"),
            &config,
        )
        .unwrap_or_else(|error| {
            panic!("non-opted-in {example} artifacts must stay current: {error:#}")
        });
    }
}
