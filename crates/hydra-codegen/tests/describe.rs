//! Opt-in generated `describe` contract surface (HYDRA-41): one contract
//! document, generated `describe` CLI data helpers, and a read-only route.

use std::fs;

use hydra_codegen::{
    GenerateConfig, generate_all, validate_generation, verify_generated, write_generated,
};
use serde_json::Value;

const DEFINITION: &str = r#"
operations:
  - name: zeta
    description: "Line one.\nLine two — punctuation: “quotes”, em—dash & <tags>."
    method: GET
    path: /zeta
    read: true
    output_type: Vec<Zeta>
    parameters:
      - name: beta
        description: Second input.
        type: string
        required: false
        location: query
      - name: alpha
        description: First input.
        type: u32
        required: true
        location: query
  - name: alpha
    description: Alpha command.
    method: POST
    path: /alpha
    read: false
    output_type: "()"
    parameters: []
    surfaces: [cli]
    cli_command: alpha-run
  - name: omega
    description: Omega events.
    method: GET
    path: /events
    read: true
    output_type: Event
    parameters: []
    delivery: sse
    surfaces: [http]
"#;

fn describe_config() -> GenerateConfig {
    serde_yaml::from_str(
        "http_dispatch_fn: super::dispatch\nhttp_state_type: crate::State\ndescribe:\n  cli: true\n  http_path: /contract\n",
    )
    .expect("describe generation config parses")
}

fn definition() -> hydra_core::ApiDefinition {
    serde_yaml::from_str(DEFINITION).expect("test definition parses")
}

fn operation<'a>(contract: &'a Value, name: &str) -> &'a Value {
    contract["operations"]
        .as_array()
        .expect("operations array")
        .iter()
        .find(|operation| operation["name"] == name)
        .expect("operation present")
}

#[test]
fn contract_document_projects_declared_inputs_and_stable_order() {
    let artifacts = generate_all(&definition(), &describe_config());
    let contract: Value = serde_json::from_str(
        artifacts
            .contract_json
            .as_deref()
            .expect("contract document generated"),
    )
    .expect("contract document is JSON");

    let names: Vec<&str> = contract["operations"]
        .as_array()
        .expect("operations array")
        .iter()
        .filter_map(|operation| operation["name"].as_str())
        .collect();
    assert_eq!(names, ["alpha", "omega", "zeta"]);

    let zeta = operation(&contract, "zeta");
    assert_eq!(
        zeta["description"],
        "Line one.\nLine two — punctuation: “quotes”, em—dash & <tags>."
    );
    let parameters: Vec<&str> = zeta["parameters"]
        .as_array()
        .expect("parameters array")
        .iter()
        .filter_map(|parameter| parameter["name"].as_str())
        .collect();
    assert_eq!(parameters, ["alpha", "beta"]);
    assert_eq!(zeta["parameters"][0]["type"], "u32");
    assert_eq!(zeta["parameters"][0]["required"], true);
    assert_eq!(zeta["parameters"][0]["location"], "query");
    assert_eq!(zeta["parameters"][1]["type"], "string");
    assert_eq!(zeta["read"], true);
    assert_eq!(zeta["method"], "GET");
    assert_eq!(zeta["path"], "/zeta");
    assert_eq!(zeta["output_type"], "Vec<Zeta>");
    assert_eq!(zeta["delivery"], "unary");
    assert_eq!(
        zeta["surfaces"],
        serde_json::json!(["http", "cli", "mcp", "ts_client"])
    );
    assert_eq!(zeta["http_error_responses"], serde_json::json!([]));
    assert_eq!(zeta["cli_command"], Value::Null);

    let alpha = operation(&contract, "alpha");
    assert_eq!(alpha["surfaces"], serde_json::json!(["cli"]));
    assert_eq!(alpha["cli_command"], "alpha-run");
    assert_eq!(alpha["read"], false);

    let omega = operation(&contract, "omega");
    assert_eq!(omega["surfaces"], serde_json::json!(["http"]));
    assert_eq!(omega["delivery"], "sse");
}

#[test]
fn describe_is_absent_by_default_and_keeps_existing_artifacts_current() {
    let config = GenerateConfig::default();
    let artifacts = generate_all(&definition(), &config);
    assert!(artifacts.contract_json.is_none());
    assert!(!artifacts.cli_rs.contains("Describe"));
    assert!(!artifacts.cli_rs.contains("GENERATED_CONTRACT_JSON"));
    assert!(!artifacts.http_rs.contains("GENERATED_CONTRACT_JSON"));

    // A project that does not opt in must still verify against its committed
    // four artifacts; the observe-only check must not demand contract.json.
    let root = env!("CARGO_MANIFEST_DIR");
    let security_scan_config: GenerateConfig =
        serde_yaml::from_str(include_str!("../../../examples/security-scan/hydra.yaml"))
            .expect("security-scan config parses");
    verify_generated(
        format!("{root}/../../examples/security-scan/api/operations.yaml"),
        format!("{root}/../../examples/security-scan/generated"),
        &security_scan_config,
    )
    .expect("non-opt-in example artifacts stay current");
}

#[test]
fn describe_generation_is_byte_deterministic_and_check_covered() {
    let definition = definition();
    let config = describe_config();
    let first = generate_all(&definition, &config);
    let second = generate_all(&definition, &config);
    assert_eq!(first.cli_rs, second.cli_rs);
    assert_eq!(first.http_rs, second.http_rs);
    assert_eq!(first.mcp_json, second.mcp_json);
    assert_eq!(first.ts_client_ts, second.ts_client_ts);
    assert_eq!(first.contract_json, second.contract_json);

    let temp = tempfile::tempdir().expect("temporary describe artifact directory");
    let fixture = temp.path().join("fixture");
    fs::create_dir_all(fixture.join("api")).expect("fixture api directory");
    fs::write(fixture.join("api/operations.yaml"), DEFINITION).expect("write definition");
    let first_dir = fixture.join("generated");
    write_generated(&first_dir, &first).expect("write first describe artifacts");
    let second_dir = temp.path().join("second");
    write_generated(&second_dir, &second).expect("write second describe artifacts");
    for artifact in [
        "cli.rs",
        "http.rs",
        "mcp.json",
        "ts_client/index.ts",
        "contract.json",
    ] {
        let artifact = artifact.replace("ts_client/", "ts-client/");
        let first_bytes = fs::read(first_dir.join(&artifact)).expect("read first artifact");
        let second_bytes = fs::read(second_dir.join(&artifact)).expect("read second artifact");
        assert_eq!(
            first_bytes, second_bytes,
            "two writes differ for {artifact}"
        );
    }
    verify_generated(fixture.join("api/operations.yaml"), &first_dir, &config)
        .expect("write output passes the freshness check");
}

#[test]
fn describe_generation_rejects_command_and_route_clashes() {
    let config = describe_config();

    let clashing_command: hydra_core::ApiDefinition = serde_yaml::from_str(
        r"
operations:
  - name: describe
    description: Collides with the generated describe command.
    method: GET
    path: /describe
    read: true
    output_type: Value
    parameters: []
    surfaces: [cli]
",
    )
    .expect("command-clash definition parses");
    let error =
        validate_generation(&clashing_command, &config).expect_err("command clash rejected");
    assert!(format!("{error:#}").contains("collides"));

    let route_clash: hydra_core::ApiDefinition = serde_yaml::from_str(
        r"
operations:
  - name: alpha
    description: Alpha.
    method: GET
    path: /alpha
    read: true
    output_type: Value
    parameters: []
    surfaces: [http]
",
    )
    .expect("route-clash definition parses");
    let mut route_config = config.clone();
    route_config.describe.http_path = Some("/alpha".to_owned());
    let error = validate_generation(&route_clash, &route_config).expect_err("route clash rejected");
    assert!(format!("{error:#}").contains("collides"));

    for invalid in ["contract", "/contract/{id}", ""] {
        let mut invalid_config = config.clone();
        invalid_config.describe.http_path = Some(invalid.to_owned());
        assert!(
            validate_generation(&route_clash, &invalid_config).is_err(),
            "{invalid:?} must be rejected"
        );
    }

    assert!(validate_generation(&definition(), &config).is_ok());
}

#[test]
fn describe_config_rejects_unknown_fields() {
    assert!(
        serde_yaml::from_str::<GenerateConfig>(
            "http_dispatch_fn: super::dispatch\nhttp_state_type: crate::State\ndescribe:\n  cli: true\n  unknown: value\n"
        )
        .is_err()
    );
}

#[test]
fn generated_describe_surfaces_reference_the_committed_document() {
    let artifacts = generate_all(&definition(), &describe_config());
    let cli = artifacts.cli_rs;
    let http = artifacts.http_rs;
    assert!(cli.contains("Describe(DescribeArgs)"));
    assert!(cli.contains("pub fn describe(&self) -> Option<i32>"));
    assert!(cli.contains("include_str!(\"contract.json\")"));
    assert!(cli.contains("unknown operation: {name}"));
    assert!(http.contains("include_str!(\"contract.json\")"));
    assert!(http.contains(".route(\"/contract\", get(describe_contract))"));
    assert!(http.contains("axum::http::header::CONTENT_TYPE"));
}

#[test]
fn contract_artifact_is_checked_when_opted_in() {
    let definition = definition();
    let config = describe_config();
    let temp = tempfile::tempdir().expect("temporary contract check directory");
    let fixture = temp.path();
    fs::create_dir_all(fixture.join("api")).expect("fixture api directory");
    fs::write(fixture.join("api/operations.yaml"), DEFINITION).expect("write definition");
    let artifacts = generate_all(&definition, &config);
    write_generated(fixture.join("generated"), &artifacts).expect("write artifacts");
    verify_generated(
        fixture.join("api/operations.yaml"),
        fixture.join("generated"),
        &config,
    )
    .expect("fresh contract passes check");
    fs::remove_file(fixture.join("generated/contract.json")).expect("remove contract");
    let error = verify_generated(
        fixture.join("api/operations.yaml"),
        fixture.join("generated"),
        &config,
    )
    .expect_err("missing contract fails check");
    assert!(format!("{error:#}").contains("contract.json"));
}
