//! Hydra code generator: projects an [`ApiDefinition`] onto four committed
//! artifacts — CLI structs (clap), HTTP routes (axum), MCP tool schemas
//! (JSON), and a fetch-based TypeScript client — from one explicit source of
//! truth. No name-based inference: the definition declares method, path,
//! parameter locations, and surface allowlists, and every surface emits from
//! that single declaration.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::{fs, path::Path};

use anyhow::{Context, Result};
use hydra_core::{
    ApiDefinition, Delivery, HttpErrorResponse, HttpMethod, ModelSchema, Operation, Parameter,
    ParameterLocation, Surface,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Append a formatted chunk to the output string (pedantic-clean wrapper).
macro_rules! push_fmt {
    ($out:expr, $($arg:tt)*) => {
        let _ = write!($out, $($arg)*);
    };
}

/// Zero-runtime-dependency framing/lifecycle runtime emitted only when at
/// least one SSE operation opts into the TypeScript client surface. It
/// carries no project-specific values; the exact contract is documented in
/// the generated module and the Hydra README.
const SSE_TS_RUNTIME: &str = include_str!("sse_runtime.ts");

/// Draft advertised by self-contained MCP `outputSchema` values.
const JSON_SCHEMA_DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

/// Opt-in configuration for the generated `describe` contract surface.
///
/// The contract document (`generated/contract.json`) is generated only when
/// at least one surface is enabled. `cli` generates a `describe` subcommand
/// into `cli.rs`; `http_path` generates a read-only GET route at that exact
/// path inside the generated router. Both read the same compiled document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DescribeConfig {
    /// Emit the generated `describe` CLI subcommand.
    #[serde(default)]
    pub cli: bool,
    /// Emit a read-only GET route at this exact static path, e.g. `/contract`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_path: Option<String>,
}

impl DescribeConfig {
    /// Whether any describe surface is enabled.
    #[must_use]
    pub const fn enabled(&self) -> bool {
        self.cli || self.http_path.is_some()
    }
}

/// Opt-in scope for the generated request-context seam.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RequestContextScope {
    /// Only the explicitly listed operations extract a request context.
    #[default]
    Operations,
    /// Every unary, non-streaming, non-raw-response HTTP operation extracts a
    /// request context.
    Project,
}

/// Opt-in request-context seam for generated HTTP handlers.
///
/// The context is extracted from request parts only — before any
/// body-consuming extractor — and passed to the declared dispatch function as
/// a separate typed argument. A typed extraction rejection is routed through
/// the declared consumer mapper without calling dispatch, the handler body or
/// any provider work. Absent by default: definitions and configs without this
/// table regenerate byte-identically.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequestContextConfig {
    /// Opt-in scope: `operations` (the explicit set below) or `project`
    /// (every eligible HTTP operation).
    #[serde(default)]
    pub scope: RequestContextScope,
    /// Explicit operation names when `scope: operations`; must be empty when
    /// `scope: project`.
    #[serde(default)]
    pub operations: Vec<String>,
    /// Consumer-owned context type path, passed to dispatch as
    /// `Option<&ContextType>`.
    pub context_type: String,
    /// Consumer-owned extractor symbol over request parts only, called as
    /// `extractor(&axum::http::request::Parts)`.
    pub extractor: String,
    /// Consumer-owned mapper from the extractor's typed rejection to an axum
    /// response, called as `map_err(rejection_mapper)`.
    pub rejection_mapper: String,
}

impl RequestContextConfig {
    /// Whether one operation opts into the request-context seam.
    fn includes(&self, operation: &Operation) -> bool {
        match self.scope {
            RequestContextScope::Project => is_request_context_eligible(operation),
            RequestContextScope::Operations => {
                self.operations.iter().any(|name| name == &operation.name)
            }
        }
    }

    /// Validate table-only constraints before any definition is loaded.
    fn validate(&self) -> Result<()> {
        for (label, value) in [
            ("context_type", &self.context_type),
            ("extractor", &self.extractor),
            ("rejection_mapper", &self.rejection_mapper),
        ] {
            anyhow::ensure!(
                !value.trim().is_empty(),
                "request_context.{label} must not be empty"
            );
        }
        match self.scope {
            RequestContextScope::Operations => {
                anyhow::ensure!(
                    !self.operations.is_empty(),
                    "request_context.operations must list at least one operation when scope is `operations`"
                );
                let mut unique = BTreeSet::new();
                for name in &self.operations {
                    anyhow::ensure!(
                        !name.trim().is_empty(),
                        "request_context.operations must not contain an empty operation name"
                    );
                    anyhow::ensure!(
                        unique.insert(name),
                        "duplicate request_context operation name: {name}"
                    );
                }
            }
            RequestContextScope::Project => {
                anyhow::ensure!(
                    self.operations.is_empty(),
                    "request_context.operations must be empty when scope is `project`"
                );
            }
        }
        Ok(())
    }
}

/// Whether an operation can carry the request-context seam: it must generate
/// the HTTP surface and stay unary (SSE and raw responses are out of this
/// slice).
fn is_request_context_eligible(operation: &Operation) -> bool {
    operation.generates_http() && !operation.is_sse() && !operation.is_raw_response()
}

/// Generation options: the per-project knobs that iris hard-coded.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct GenerateConfig {
    /// Where generated handlers send operation inputs, e.g.
    /// `super::execute_generated_operation`. Emits
    /// `<target>(&state, "<op>", GeneratedOperationInput { .. })`.
    pub http_dispatch_fn: String,
    /// The axum state type generated handlers accept, e.g. `crate::app::AppState`.
    pub http_state_type: String,
    /// Where the SSE binding hooks live, e.g. `super::`.
    #[serde(default = "default_sse_binding_prefix")]
    pub sse_binding_prefix: String,
    /// Where generated raw-request handlers send operation inputs, e.g.
    /// `super::execute_generated_raw_operation`. Only used when the
    /// definition contains `raw_request: true` operations. Emits
    /// `<target>(&state, "<op>", GeneratedRawOperationInput { .. })`.
    #[serde(default = "default_http_raw_dispatch_fn")]
    pub http_raw_dispatch_fn: String,
    /// Where generated finite raw-response handlers send their extracted
    /// operation inputs, e.g. `super::execute_generated_raw_response`. The
    /// consumer target returns one exact `Vec<u8>` body; Hydra fixes status
    /// 200 and the declared Content-Type.
    #[serde(default = "default_http_raw_response_dispatch_fn")]
    pub http_raw_response_dispatch_fn: String,
    /// Header line identifying the generator in committed artifacts.
    #[serde(default = "default_generator_name")]
    pub generator_name: String,
    /// Exported class name for the generated TypeScript client.
    #[serde(default = "default_ts_client_name")]
    pub ts_client_name: String,
    /// Optional generated `describe` contract surface. Disabled by default:
    /// with neither `cli` nor `http_path` set the four existing artifacts
    /// stay byte-identical.
    #[serde(default)]
    pub describe: DescribeConfig,
    /// Optional opt-in request-context seam for generated HTTP handlers.
    /// Disabled by default: without this table every artifact regenerates
    /// byte-identically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_context: Option<RequestContextConfig>,
}

fn default_sse_binding_prefix() -> String {
    "super::".to_string()
}

fn default_http_raw_dispatch_fn() -> String {
    "super::execute_generated_raw_operation".to_string()
}

fn default_http_raw_response_dispatch_fn() -> String {
    "super::execute_generated_raw_response".to_string()
}

fn default_generator_name() -> String {
    "hydra".to_string()
}

fn default_ts_client_name() -> String {
    "HydraClient".to_string()
}

impl Default for GenerateConfig {
    fn default() -> Self {
        Self {
            http_dispatch_fn: "super::execute_generated_operation".to_string(),
            http_state_type: "crate::app::AppState".to_string(),
            sse_binding_prefix: default_sse_binding_prefix(),
            http_raw_dispatch_fn: default_http_raw_dispatch_fn(),
            http_raw_response_dispatch_fn: default_http_raw_response_dispatch_fn(),
            generator_name: default_generator_name(),
            ts_client_name: default_ts_client_name(),
            describe: DescribeConfig::default(),
            request_context: None,
        }
    }
}

impl GenerateConfig {
    /// Validate configuration that affects generated TypeScript identifiers.
    ///
    /// Rust dispatch paths remain consumer-owned strings, but the exported
    /// client class is emitted directly into TypeScript and must be a safe,
    /// non-reserved identifier that cannot shadow the shared generated types.
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            is_ts_identifier(&self.ts_client_name),
            "ts_client_name must be a non-reserved TypeScript identifier: {}",
            self.ts_client_name
        );
        anyhow::ensure!(
            !matches!(
                self.ts_client_name.as_str(),
                "ClientOptions" | "ApiError" | "JsonValue"
            ),
            "ts_client_name collides with a generated TypeScript type: {}",
            self.ts_client_name
        );
        if let Some(context) = &self.request_context {
            context.validate()?;
        }
        Ok(())
    }
}

/// Generate all committed artifacts for a definition.
#[must_use]
pub fn generate_all(definition: &ApiDefinition, config: &GenerateConfig) -> GeneratedArtifacts {
    assert!(
        validate_describe_generation(definition, config).is_ok()
            && validate_request_context_generation(definition, config).is_ok(),
        "invalid describe or request-context generation configuration or collision"
    );
    GeneratedArtifacts {
        cli_rs: generate_cli(definition, config),
        http_rs: generate_http(definition, config),
        mcp_json: generate_mcp(definition),
        ts_client_ts: generate_ts_client(definition, config),
        contract_json: config
            .describe
            .enabled()
            .then(|| generate_contract(definition)),
    }
}

/// Validate cross-definition/configuration collisions before generating
/// TypeScript identifiers.
///
/// CLI callers should run this before `write` or `check` so invalid
/// combinations produce structured errors rather than reaching the generator's
/// defensive assertion.
pub fn validate_generation(definition: &ApiDefinition, config: &GenerateConfig) -> Result<()> {
    validate_ts_client_generation(definition, config)?;
    validate_describe_generation(definition, config)?;
    validate_request_context_generation(definition, config)
}

/// Validate the opt-in request-context seam against the definition.
///
/// The seam is explicit: every selected name must be one declared, unary,
/// non-SSE HTTP operation. SSE and raw-response operations are outside this
/// slice, and nothing is inferred from operation names, path shapes or hints.
fn validate_request_context_generation(
    definition: &ApiDefinition,
    config: &GenerateConfig,
) -> Result<()> {
    let Some(context) = &config.request_context else {
        return Ok(());
    };
    context.validate()?;
    if context.scope == RequestContextScope::Operations {
        for name in &context.operations {
            let Some(operation) = definition
                .operations
                .iter()
                .find(|operation| operation.name == *name)
            else {
                anyhow::bail!(
                    "request_context operation {name} is not declared in the API definition"
                );
            };
            anyhow::ensure!(
                operation.generates_http(),
                "request_context operation {} does not generate the http surface",
                operation.name
            );
            anyhow::ensure!(
                !operation.is_sse(),
                "request_context operation {} uses delivery: sse; \
                 the request-context seam is unary-only",
                operation.name
            );
            anyhow::ensure!(
                !operation.is_raw_response(),
                "request_context operation {} uses raw_response; \
                 the request-context seam is unary-only",
                operation.name
            );
        }
    } else {
        anyhow::ensure!(
            definition
                .operations
                .iter()
                .any(is_request_context_eligible),
            "request_context scope `project` selects no unary HTTP operations"
        );
    }
    Ok(())
}

/// Validate the opt-in generated `describe` surface configuration.
///
/// Enabling a surface must not shadow an existing generated command or route.
fn validate_describe_generation(definition: &ApiDefinition, config: &GenerateConfig) -> Result<()> {
    if config.describe.cli {
        for operation in definition
            .operations
            .iter()
            .filter(|operation| operation.generates_cli())
        {
            let command = operation
                .cli_command
                .clone()
                .unwrap_or_else(|| operation.name.clone());
            anyhow::ensure!(
                command != "describe",
                "generated `describe` subcommand collides with operation {} CLI command",
                operation.name
            );
        }
    }
    if let Some(path) = &config.describe.http_path {
        anyhow::ensure!(
            path.starts_with('/'),
            "describe.http_path must start with /: {path}"
        );
        anyhow::ensure!(
            !path.contains(['{', '}']),
            "describe.http_path must be a static path without placeholders: {path}"
        );
        for operation in definition
            .operations
            .iter()
            .filter(|operation| operation.generates_http())
        {
            anyhow::ensure!(
                operation.path != *path,
                "describe.http_path {path} collides with operation {} HTTP route",
                operation.name
            );
        }
    }
    Ok(())
}

/// Generated artifact bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedArtifacts {
    /// Generated clap command metadata/structs.
    pub cli_rs: String,
    /// Generated axum route metadata and handlers.
    pub http_rs: String,
    /// Generated MCP tool schema JSON.
    pub mcp_json: String,
    /// Generated fetch-based TypeScript client module.
    pub ts_client_ts: String,
    /// Generated contract document, present only when a `describe` surface is
    /// opted in.
    pub contract_json: Option<String>,
}

/// Write generated artifacts under a directory.
pub fn write_generated(dir: impl AsRef<Path>, artifacts: &GeneratedArtifacts) -> Result<()> {
    let dir = dir.as_ref();
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    write_if_changed(dir.join("cli.rs"), &artifacts.cli_rs)?;
    write_if_changed(dir.join("http.rs"), &artifacts.http_rs)?;
    write_if_changed(dir.join("mcp.json"), &artifacts.mcp_json)?;
    if let Some(contract) = &artifacts.contract_json {
        write_if_changed(dir.join("contract.json"), contract)?;
    }
    let ts_dir = dir.join("ts-client");
    fs::create_dir_all(&ts_dir).with_context(|| format!("create {}", ts_dir.display()))?;
    write_if_changed(ts_dir.join("index.ts"), &artifacts.ts_client_ts)?;
    Ok(())
}

/// Verify committed generated artifacts match the API definition.
pub fn verify_generated(
    definition_path: impl AsRef<Path>,
    generated_dir: impl AsRef<Path>,
    config: &GenerateConfig,
) -> Result<()> {
    let definition = hydra_core::load_api_definition(definition_path)?;
    validate_generation(&definition, config)
        .context("validate generated TypeScript identifiers")?;
    let expected = generate_all(&definition, config);
    let dir = generated_dir.as_ref();

    compare_file(dir.join("cli.rs"), &expected.cli_rs)?;
    compare_file(dir.join("http.rs"), &expected.http_rs)?;
    compare_file(dir.join("mcp.json"), &expected.mcp_json)?;
    if let Some(contract) = &expected.contract_json {
        compare_file(dir.join("contract.json"), contract)?;
    }
    compare_file(
        dir.join("ts-client").join("index.ts"),
        &expected.ts_client_ts,
    )?;
    Ok(())
}

// ── CLI surface ────────────────────────────────────────────────────────────

fn generate_cli(definition: &ApiDefinition, config: &GenerateConfig) -> String {
    let mut out = generated_header("CLI command structs generated from the API definition");
    out.push_str("use clap::{Args, Subcommand};\n");
    out.push_str("use serde::{Deserialize, Serialize};\n\n");
    out.push_str("#[derive(Debug, Clone, Subcommand)]\n");
    out.push_str("pub enum GeneratedCommand {\n");
    for operation in cli_operations(definition) {
        push_doc_comment(&mut out, "    ", &operation.description);
        out.push_str("    ");
        out.push_str(&cli_variant_name(operation));
        out.push('(');
        out.push_str(&cli_variant_name(operation));
        out.push_str("Args),\n");
    }
    if config.describe.cli {
        out.push_str(
            "    /// Describe the generated contract: operations, inputs and locations.\n",
        );
        out.push_str("    Describe(DescribeArgs),\n");
    }
    out.push_str("}\n\n");

    out.push_str("impl GeneratedCommand {\n");
    out.push_str("    pub const fn operation_name(&self) -> &'static str {\n");
    out.push_str("        match self {\n");
    for operation in cli_operations(definition) {
        out.push_str("            Self::");
        out.push_str(&cli_variant_name(operation));
        out.push_str("(_) => ");
        out.push_str(&rust_string_literal(&operation.name));
        out.push_str(",\n");
    }
    if config.describe.cli {
        out.push_str("            Self::Describe(_) => \"describe\",\n");
    }
    out.push_str("        }\n");
    out.push_str("    }\n\n");
    out.push_str("    pub fn parameters_json(&self) -> serde_json::Value {\n");
    out.push_str("        match self {\n");
    for operation in cli_operations(definition) {
        out.push_str("            Self::");
        out.push_str(&cli_variant_name(operation));
        // Underscore the binding only for zero-parameter operations so the
        // generated file compiles warning-free.
        let binder = if operation.parameters.is_empty() {
            "_args"
        } else {
            "args"
        };
        out.push('(');
        out.push_str(binder);
        out.push_str(") => serde_json::json!({");
        for (index, parameter) in operation.parameters.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            push_parameters_json_entry(&mut out, parameter);
        }
        out.push_str("}),\n");
    }
    if config.describe.cli {
        out.push_str("            Self::Describe(_) => serde_json::json!({}),\n");
    }
    out.push_str("        }\n");
    out.push_str("    }\n");
    out.push_str("}\n\n");

    push_cli_args_structs(&mut out, definition);

    if config.describe.cli {
        push_describe_cli(&mut out);
    }

    if out.ends_with("\n\n") {
        out.pop();
    }
    out
}

/// Emit one clap `Args` struct per CLI-generating operation.
fn push_cli_args_structs(out: &mut String, definition: &ApiDefinition) {
    for operation in cli_operations(definition) {
        out.push_str("#[derive(Debug, Clone, Serialize, Deserialize, Args)]\n");
        out.push_str("pub struct ");
        out.push_str(&cli_variant_name(operation));
        out.push_str("Args {\n");
        for parameter in &operation.parameters {
            push_doc_comment(out, "    ", &parameter.description);
            emit_cli_field(
                out,
                &parameter.name,
                parameter.ty.rust_type(),
                parameter.location == ParameterLocation::Path,
                parameter.required,
                parameter.cli.as_ref(),
                None,
            );
            if let Some(cli) = &parameter.cli {
                for companion in &cli.companions {
                    push_doc_comment(out, "    ", &companion.description);
                    emit_cli_field(
                        out,
                        &companion.field,
                        "String",
                        false,
                        false,
                        None,
                        Some(&companion.flag),
                    );
                }
            }
        }
        for output_flag in &operation.cli_output_flags {
            push_doc_comment(out, "    ", &output_flag.description);
            emit_cli_output_flag(out, output_flag);
        }
        out.push_str("}\n\n");
    }
}

/// Emit the opt-in generated `describe` subcommand and its compiled-in data.
fn push_describe_cli(out: &mut String) {
    out.push_str("/// Arguments for the generated `describe` subcommand.\n");
    out.push_str("#[derive(Debug, Clone, Args)]\n");
    out.push_str("pub struct DescribeArgs {\n");
    out.push_str("    /// Operation name to describe; omit to describe every operation.\n");
    out.push_str("    pub operation: Option<String>,\n");
    out.push_str("    /// Print the contract as machine-readable JSON.\n");
    out.push_str("    #[arg(long)]\n");
    out.push_str("    pub json: bool,\n");
    out.push_str("}\n\n");

    out.push_str("impl GeneratedCommand {\n");
    out.push_str("    /// Handle the generated `describe` subcommand.\n");
    out.push_str("    ///\n");
    out.push_str("    /// Returns the process exit code when this is `Describe`; every\n");
    out.push_str("    /// other command returns `None` so the caller dispatches normally.\n");
    out.push_str("    pub fn describe(&self) -> Option<i32> {\n");
    out.push_str("        match self {\n");
    out.push_str("            Self::Describe(args) => Some(describe_contract(args)),\n");
    out.push_str("            _ => None,\n");
    out.push_str("        }\n");
    out.push_str("    }\n");
    out.push_str("}\n\n");

    out.push_str("/// The generated contract document, compiled into this binary.\n");
    out.push_str("pub const GENERATED_CONTRACT_JSON: &str = include_str!(\"contract.json\");\n\n");

    push_describe_helpers(out);
}

/// Emit the generated `describe` rendering helpers.
fn push_describe_helpers(out: &mut String) {
    out.push_str("fn describe_contract(args: &DescribeArgs) -> i32 {\n");
    out.push_str(
        "    let contract: serde_json::Value = serde_json::from_str(GENERATED_CONTRACT_JSON)\n",
    );
    out.push_str("        .expect(\"generated `contract.json` is valid JSON\");\n");
    out.push_str("    let operations = contract\n");
    out.push_str("        .get(\"operations\")\n");
    out.push_str("        .and_then(serde_json::Value::as_array)\n");
    out.push_str("        .expect(\"generated `contract.json` carries an operations array\");\n");
    out.push_str("    if let Some(name) = args.operation.as_deref() {\n");
    out.push_str("        let Some(operation) = operations.iter().find(|operation| {\n");
    out.push_str(
        "            operation.get(\"name\").and_then(serde_json::Value::as_str) == Some(name)\n",
    );
    out.push_str("        }) else {\n");
    out.push_str("            eprintln!(\"unknown operation: {name}\");\n");
    out.push_str("            return 2;\n");
    out.push_str("        };\n");
    out.push_str("        if args.json {\n");
    out.push_str("            return print_json(operation);\n");
    out.push_str("        }\n");
    out.push_str("        println!(\"{}\", render_operation(operation));\n");
    out.push_str("        return 0;\n");
    out.push_str("    }\n");
    out.push_str("    if args.json {\n");
    out.push_str("        return print_json(&contract);\n");
    out.push_str("    }\n");
    out.push_str("    for (index, operation) in operations.iter().enumerate() {\n");
    out.push_str("        if index > 0 {\n");
    out.push_str("            println!();\n");
    out.push_str("        }\n");
    out.push_str("        println!(\"{}\", render_operation(operation));\n");
    out.push_str("    }\n");
    out.push_str("    0\n");
    out.push_str("}\n\n");

    out.push_str("fn print_json(value: &serde_json::Value) -> i32 {\n");
    out.push_str("    match serde_json::to_string_pretty(value) {\n");
    out.push_str("        Ok(rendered) => {\n");
    out.push_str("            println!(\"{rendered}\");\n");
    out.push_str("            0\n");
    out.push_str("        }\n");
    out.push_str("        Err(error) => {\n");
    out.push_str("            eprintln!(\"failed to render contract: {error}\");\n");
    out.push_str("            1\n");
    out.push_str("        }\n");
    out.push_str("    }\n");
    out.push_str("}\n\n");

    push_describe_renderer(out);
}

/// Emit the readable one-operation renderer used by `describe`.
fn push_describe_renderer(out: &mut String) {
    out.push_str("fn render_operation(operation: &serde_json::Value) -> String {\n");
    out.push_str("    let text = |key: &str| {\n");
    out.push_str("        operation\n");
    out.push_str("            .get(key)\n");
    out.push_str("            .and_then(serde_json::Value::as_str)\n");
    out.push_str("            .unwrap_or_default()\n");
    out.push_str("            .to_owned()\n");
    out.push_str("    };\n");
    out.push_str("    let mut lines = vec![format!(\n");
    out.push_str("        \"{} — {} {}\",\n");
    out.push_str("        text(\"name\"),\n");
    out.push_str("        text(\"method\"),\n");
    out.push_str("        text(\"path\")\n");
    out.push_str("    )];\n");
    out.push_str("    let description = text(\"description\");\n");
    out.push_str("    if !description.is_empty() {\n");
    out.push_str("        lines.push(format!(\"  {description}\"));\n");
    out.push_str("    }\n");
    out.push_str("    let read = operation\n");
    out.push_str("        .get(\"read\")\n");
    out.push_str("        .and_then(serde_json::Value::as_bool)\n");
    out.push_str("        .unwrap_or(false);\n");
    out.push_str("    let surfaces = operation\n");
    out.push_str("        .get(\"surfaces\")\n");
    out.push_str("        .and_then(serde_json::Value::as_array)\n");
    out.push_str("        .map_or_else(String::new, |items| {\n");
    out.push_str("            items\n");
    out.push_str("                .iter()\n");
    out.push_str("                .filter_map(serde_json::Value::as_str)\n");
    out.push_str("                .collect::<Vec<_>>()\n");
    out.push_str("                .join(\", \")\n");
    out.push_str("        });\n");
    out.push_str("    lines.push(format!(\n");
    out.push_str("        \"  read: {read}; output: {}; delivery: {}; surfaces: {surfaces}\",\n");
    out.push_str("        text(\"output_type\"),\n");
    out.push_str("        text(\"delivery\")\n");
    out.push_str("    ));\n");
    out.push_str("    let parameters: &[serde_json::Value] = operation\n");
    out.push_str("        .get(\"parameters\")\n");
    out.push_str("        .and_then(serde_json::Value::as_array)\n");
    out.push_str("        .map_or(&[], Vec::as_slice);\n");
    out.push_str("    if parameters.is_empty() {\n");
    out.push_str("        lines.push(\"  inputs: none\".to_owned());\n");
    out.push_str("    } else {\n");
    out.push_str("        lines.push(\"  inputs:\".to_owned());\n");
    out.push_str("        for parameter in parameters {\n");
    out.push_str("            let field = |key: &str| {\n");
    out.push_str("                parameter\n");
    out.push_str("                    .get(key)\n");
    out.push_str("                    .and_then(serde_json::Value::as_str)\n");
    out.push_str("                    .unwrap_or_default()\n");
    out.push_str("                    .to_owned()\n");
    out.push_str("            };\n");
    out.push_str("            let required = parameter\n");
    out.push_str("                .get(\"required\")\n");
    out.push_str("                .and_then(serde_json::Value::as_bool)\n");
    out.push_str("                .unwrap_or(false);\n");
    out.push_str("            lines.push(format!(\n");
    out.push_str("                \"    - {} ({}, {}, {}): {}\",\n");
    out.push_str("                field(\"name\"),\n");
    out.push_str("                field(\"location\"),\n");
    out.push_str("                if required { \"required\" } else { \"optional\" },\n");
    out.push_str("                field(\"type\"),\n");
    out.push_str("                field(\"description\")\n");
    out.push_str("            ));\n");
    out.push_str("        }\n");
    out.push_str("    }\n");
    out.push_str("    lines.join(\"\\n\")\n");
    out.push_str("}\n\n");
}

/// Emit one clap field for a generated CLI args struct.
///
/// Path-location parameters stay positional (no attribute), preserving
/// the pre-existing contract. Companion fields are always optional
/// repeatable strings with an explicitly declared flag name. Parameter
/// fields with a CLI representation override follow it: an explicit flag
/// name when declared, and `multiple` → `Option<Vec<String>>` with
/// `ArgAction::Append`. When no flag is declared, clap derives the long
/// flag from the field name (`snake_case` → kebab-case).
fn emit_cli_field(
    out: &mut String,
    field: &str,
    rust_type: &str,
    positional: bool,
    required: bool,
    cli: Option<&hydra_core::CliOverride>,
    companion_flag: Option<&str>,
) {
    let mut field_type = if required && companion_flag.is_none() && !cli.is_some_and(|c| c.multiple)
    {
        rust_type.to_owned()
    } else {
        format!("Option<{rust_type}>")
    };
    let attribute = if let Some(flag) = companion_flag {
        field_type = "Option<Vec<String>>".to_string();
        format!("    #[arg(long = \"{flag}\", action = clap::ArgAction::Append)]\n")
    } else if let Some(cli) = cli {
        if cli.multiple {
            field_type = "Option<Vec<String>>".to_string();
            format!(
                "    #[arg(long = \"{}\", action = clap::ArgAction::Append, required = {required})]\n",
                cli.effective_flag(field)
            )
        } else if let Some(flag) = &cli.flag {
            // An explicitly declared flag name is emitted verbatim.
            format!("    #[arg(long = \"{flag}\")]\n")
        } else {
            "    #[arg(long)]\n".to_owned()
        }
    } else if positional {
        String::new()
    } else {
        "    #[arg(long)]\n".to_owned()
    };
    out.push_str(&attribute);
    out.push_str("    pub ");
    out.push_str(field);
    out.push_str(": ");
    out.push_str(&field_type);
    out.push_str(",\n");
}

/// Emit one explicit CLI-only boolean presentation flag.
///
/// Output flags are never request parameters, so `parameters_json()` omits
/// them. `SetTrue` gives the public boolean contract directly: absent is
/// `false`, present is `true`, and clap rejects a supplied value.
fn emit_cli_output_flag(out: &mut String, output_flag: &hydra_core::CliOutputFlag) {
    push_fmt!(
        out,
        "    #[arg(long = {}, action = clap::ArgAction::SetTrue)]\n",
        rust_string_literal(&output_flag.flag)
    );
    out.push_str("    pub ");
    out.push_str(&output_flag.field);
    out.push_str(": bool,\n");
}

fn cli_operations(definition: &ApiDefinition) -> impl Iterator<Item = &Operation> {
    definition.operations.iter().filter(|o| o.generates_cli())
}

/// Emit one `"wire_name": args.field` entry of a generated
/// `parameters_json()` match arm.
///
/// CLI representation overrides transform the CLI input back into the
/// wire shape: repeatable flags become arrays (defaulting to empty),
/// companions ride alongside as sibling keys.
fn push_parameters_json_entry(out: &mut String, parameter: &Parameter) {
    out.push_str(&rust_string_literal(&parameter.name));
    out.push_str(": ");
    out.push_str("args.");
    out.push_str(&parameter.name);
    match &parameter.cli {
        Some(cli) => {
            if cli.multiple {
                // `required = true` multiple flags are enforced by clap at
                // parse time; unwrap_or_default() covers the optional case.
                out.push_str(".clone().unwrap_or_default()");
            } else {
                out.push_str(".clone()");
            }
            for companion in &cli.companions {
                out.push_str(", ");
                out.push_str(&rust_string_literal(&companion.field));
                out.push_str(": args.");
                out.push_str(&companion.field);
                out.push_str(".clone()");
            }
        }
        None => {
            if matches!(parameter.ty, hydra_core::ParameterType::String) || !parameter.required {
                out.push_str(".clone()");
            }
        }
    }
}

// ── HTTP surface ───────────────────────────────────────────────────────────

/// Which axum imports the generated HTTP module needs, derived from what
/// the definition's unary operations actually use.
#[derive(Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
struct HttpImportPlan {
    /// Path extractor needed.
    path: bool,
    /// Query extractor needed.
    query: bool,
    /// Json extractor needed (non-raw body params).
    body_json: bool,
    /// `HeaderMap` + `Bytes` needed (raw-request operations).
    raw: bool,
    /// `get` router method needed.
    get: bool,
    /// `post` router method needed.
    post: bool,
}

impl HttpImportPlan {
    /// Analyze the definition's unary HTTP operations.
    fn analyze(unary_ops: &[&Operation]) -> Self {
        let any = |predicate: &dyn Fn(&&Operation) -> bool| unary_ops.iter().any(predicate);
        Self {
            path: any(&|o| {
                o.parameters
                    .iter()
                    .any(|p| p.location == ParameterLocation::Path)
            }),
            query: !unary_ops.is_empty(),
            // Raw-request handlers extract the body as bytes themselves,
            // so only non-raw unary operations pull in the Json extractor.
            body_json: any(&|o| {
                !o.is_raw_request()
                    && o.parameters
                        .iter()
                        .any(|p| p.location == ParameterLocation::Body)
            }),
            raw: any(&|o| o.is_raw_request()),
            get: any(&|o| o.method == HttpMethod::Get),
            post: any(&|o| o.method == HttpMethod::Post),
        }
    }
}

fn generate_http(definition: &ApiDefinition, config: &GenerateConfig) -> String {
    let mut out = generated_header("HTTP route handlers generated from the API definition");
    out.push_str("use std::collections::BTreeMap;\n\n");
    // Emit only the extractor/method imports the definition actually uses.
    let unary_ops: Vec<&Operation> = http_operations(definition)
        .filter(|operation| !operation.is_sse())
        .collect();
    let mut plan = HttpImportPlan::analyze(&unary_ops);
    if config.describe.http_path.is_some() {
        plan.get = true;
    }
    let mut extractors = vec!["State"];
    if plan.path {
        extractors.push("Path");
    }
    if plan.query {
        extractors.push("Query");
    }
    let mut methods = Vec::new();
    if plan.get {
        methods.push("get");
    }
    if plan.post {
        methods.push("post");
    }
    push_fmt!(
        out,
        "use axum::{{extract::{{{}}}, response::Response, routing::{{{}}}, Router}};\n",
        extractors.join(", "),
        methods.join(", ")
    );
    if plan.body_json {
        out.push_str("use axum::Json;\n");
    }
    if plan.raw {
        // Raw handlers take HeaderMap + Bytes directly; Bytes must come
        // last so the body is fully buffered before extraction.
        out.push_str("use axum::body::Bytes;\n");
        out.push_str("use axum::http::HeaderMap;\n");
    }
    out.push_str("use serde_json::Value;\n\n");
    if config.describe.http_path.is_some() {
        push_http_describe_surface(&mut out);
    }
    if let Some(context) = &config.request_context {
        push_request_context_surface(&mut out, context, &config.http_state_type);
    }
    out.push_str("#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n");
    out.push_str("pub struct GeneratedRoute {\n");
    out.push_str("    pub name: &'static str,\n");
    out.push_str("    pub method: &'static str,\n");
    out.push_str("    pub path: &'static str,\n");
    out.push_str("}\n\n");
    out.push_str("#[derive(Debug, Clone, Default, PartialEq, Eq)]\n");
    out.push_str("pub struct GeneratedOperationInput {\n");
    out.push_str("    pub path: BTreeMap<String, String>,\n");
    out.push_str("    pub query: BTreeMap<String, String>,\n");
    out.push_str("    pub body: Value,\n");
    out.push_str("}\n\n");
    if plan.raw {
        push_raw_input_struct(&mut out);
    }
    push_generated_routes(&mut out, definition);
    push_input_names_table(&mut out, definition);
    push_fmt!(
        out,
        "pub fn generated_router() -> Router<{}> {{\n",
        config.http_state_type
    );
    out.push_str("    Router::new()\n");
    for operation in http_operations(definition).filter(|o| !o.is_sse()) {
        out.push_str("        .route(");
        out.push_str(&rust_string_literal(&operation.path));
        out.push_str(", ");
        match operation.method {
            HttpMethod::Get => out.push_str("get("),
            HttpMethod::Post => out.push_str("post("),
        }
        out.push_str(&operation.name);
        out.push_str("))\n");
    }
    if let Some(path) = &config.describe.http_path {
        out.push_str("        .route(");
        out.push_str(&rust_string_literal(path));
        out.push_str(", get(describe_contract))\n");
    }
    out.push_str("}\n\n");

    out.push_str(&generate_sse_surface(definition, config));
    out.push_str(&generate_http_error_responses(definition));

    let unary: Vec<&Operation> = http_operations(definition)
        .filter(|operation| !operation.is_sse())
        .collect();
    for (index, operation) in unary.iter().enumerate() {
        push_unary_handler(&mut out, operation, config);
        if index + 1 < unary.len() {
            out.push('\n');
        }
    }

    out
}

/// Emit the generated static route table.
fn push_generated_routes(out: &mut String, definition: &ApiDefinition) {
    out.push_str("pub const GENERATED_ROUTES: &[GeneratedRoute] = &[\n");
    for operation in http_operations(definition).filter(|o| !o.is_sse()) {
        out.push_str("    GeneratedRoute { name: ");
        out.push_str(&rust_string_literal(&operation.name));
        out.push_str(", method: ");
        out.push_str(&rust_string_literal(operation.method.as_str()));
        out.push_str(", path: ");
        out.push_str(&rust_string_literal(&operation.path));
        out.push_str(" },\n");
    }
    out.push_str("];\n\n");
}

/// Emit the declared-input-name table and the shared undeclared-input
/// rejection helpers used by generated handlers and hand-bound SSE bindings.
///
/// The table carries only names declared in the definition — nothing is
/// inferred. Every HTTP operation (including SSE) is listed so a handwritten
/// streaming handler can apply the same check.
fn push_input_names_table(out: &mut String, definition: &ApiDefinition) {
    out.push_str("/// Declared input names for one generated operation.\n");
    out.push_str("#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n");
    out.push_str("pub struct GeneratedInputNames {\n");
    out.push_str("    pub name: &'static str,\n");
    out.push_str("    pub path: &'static [&'static str],\n");
    out.push_str("    pub query: &'static [&'static str],\n");
    out.push_str("    pub body: &'static [&'static str],\n");
    out.push_str("}\n\n");
    out.push_str("/// Every generated HTTP operation and the inputs it declares.\n");
    out.push_str("pub const GENERATED_INPUT_NAMES: &[GeneratedInputNames] = &[\n");
    for operation in http_operations(definition) {
        out.push_str("    GeneratedInputNames { name: ");
        out.push_str(&rust_string_literal(&operation.name));
        for (location, literal) in [
            (ParameterLocation::Path, "path"),
            (ParameterLocation::Query, "query"),
            (ParameterLocation::Body, "body"),
        ] {
            out.push_str(", ");
            out.push_str(literal);
            out.push_str(": &[");
            let mut first = true;
            for parameter in operation
                .parameters
                .iter()
                .filter(|parameter| parameter.location == location)
            {
                if !first {
                    out.push_str(", ");
                }
                first = false;
                out.push_str(&rust_string_literal(&parameter.name));
            }
            out.push(']');
        }
        out.push_str(" },\n");
    }
    out.push_str("];\n\n");
    out.push_str("/// Look up the declared input names for one operation.\n");
    out.push_str("#[must_use]\n");
    out.push_str("pub fn declared_input_names(operation: &str) -> Option<GeneratedInputNames> {\n");
    out.push_str("    GENERATED_INPUT_NAMES\n");
    out.push_str("        .iter()\n");
    out.push_str("        .copied()\n");
    out.push_str("        .find(|names| names.name == operation)\n");
    out.push_str("}\n\n");
    out.push_str("fn undeclared_input_response(\n");
    out.push_str("    names: &GeneratedInputNames,\n");
    out.push_str("    location: &str,\n");
    out.push_str("    key: &str,\n");
    out.push_str(") -> Response {\n");
    out.push_str("    let declared = match location {\n");
    out.push_str("        \"query\" => names.query,\n");
    out.push_str("        _ => names.body,\n");
    out.push_str("    };\n");
    out.push_str("    let body = serde_json::json!({\n");
    out.push_str("        \"error\": \"undeclared input\",\n");
    out.push_str("        \"operation\": names.name,\n");
    out.push_str("        \"location\": location,\n");
    out.push_str("        \"key\": key,\n");
    out.push_str("        \"declared\": declared,\n");
    out.push_str("    });\n");
    out.push_str("    Response::builder()\n");
    out.push_str("        .status(400)\n");
    out.push_str("        .header(\"content-type\", \"application/json\")\n");
    out.push_str("        .body(axum::body::Body::from(body.to_string()))\n");
    out.push_str("        .expect(\"generated undeclared-input response is valid\")\n");
    out.push_str("}\n\n");
    out.push_str("/// Reject the first undeclared query key with a 400 naming the\n");
    out.push_str("/// operation, the key and the declared names.\n");
    out.push_str("pub fn reject_undeclared_query(\n");
    out.push_str("    names: &GeneratedInputNames,\n");
    out.push_str("    query: &BTreeMap<String, String>,\n");
    out.push_str(") -> Option<Response> {\n");
    out.push_str("    query\n");
    out.push_str("        .keys()\n");
    out.push_str("        .find(|key| !names.query.contains(&key.as_str()))\n");
    out.push_str("        .map(|key| undeclared_input_response(names, \"query\", key))\n");
    out.push_str("}\n\n");
    out.push_str("/// Reject the first undeclared top-level body key with a 400 naming\n");
    out.push_str("/// the operation, the key and the declared names.\n");
    out.push_str("pub fn reject_undeclared_body(\n");
    out.push_str("    names: &GeneratedInputNames,\n");
    out.push_str("    body: &Value,\n");
    out.push_str(") -> Option<Response> {\n");
    out.push_str("    let object = body.as_object()?;\n");
    out.push_str("    object\n");
    out.push_str("        .keys()\n");
    out.push_str("        .find(|key| !names.body.contains(&key.as_str()))\n");
    out.push_str("        .map(|key| undeclared_input_response(names, \"body\", key))\n");
    out.push_str("}\n\n");
}

/// Emit the contract constant and read-only route handler served by the
/// opt-in HTTP `describe` surface.
fn push_http_describe_surface(out: &mut String) {
    out.push_str("/// The generated contract document, committed beside this module as\n");
    out.push_str("/// `generated/contract.json` and served at the configured path.\n");
    out.push_str("pub const GENERATED_CONTRACT_JSON: &str = include_str!(\"contract.json\");\n\n");
    out.push_str("/// Read-only contract route: serves the generated contract document\n");
    out.push_str("/// without state, provider, config or repository access.\n");
    out.push_str("async fn describe_contract() -> Response {\n");
    out.push_str("    Response::builder()\n");
    out.push_str("        .status(200)\n");
    out.push_str("        .header(axum::http::header::CONTENT_TYPE, \"application/json\")\n");
    out.push_str("        .body(axum::body::Body::from(GENERATED_CONTRACT_JSON))\n");
    out.push_str(
        "        .expect(\"generated contract response uses a static valid Content-Type\")\n",
    );
    out.push_str("}\n\n");
}

/// Emit the opt-in typed request-context wrapper.
///
/// The wrapper is a `FromRequestParts` extractor, so axum runs it before the
/// body-consuming extractor: a rejection never reaches the handler body, the
/// declared dispatch function or provider work. Only request parts are handed
/// to the consumer extractor — never shared state, the request body or a tool
/// manifest — so identity cannot be inferred from any of those.
fn push_request_context_surface(
    out: &mut String,
    context: &RequestContextConfig,
    state_type: &str,
) {
    out.push_str("/// Typed request context for opted-in operations.\n");
    out.push_str("///\n");
    out.push_str("/// Extracted from request parts before the body-consuming extractor.\n");
    out.push_str("/// The consumer extractor receives request parts only: shared state,\n");
    out.push_str("/// the request body and tool manifests are not available.\n");
    out.push_str("pub struct GeneratedRequestContext(");
    out.push_str(&context.context_type);
    out.push_str(");\n\n");
    out.push_str("impl axum::extract::FromRequestParts<");
    out.push_str(state_type);
    out.push_str("> for GeneratedRequestContext {\n");
    out.push_str("    type Rejection = Response;\n\n");
    out.push_str("    fn from_request_parts(\n");
    out.push_str("        parts: &mut axum::http::request::Parts,\n");
    out.push_str("        _state: &");
    out.push_str(state_type);
    out.push_str(",\n");
    out.push_str(
        "    ) -> impl std::future::Future<Output = Result<Self, Self::Rejection>> + Send {\n",
    );
    out.push_str("        std::future::ready(\n");
    out.push_str("            ");
    out.push_str(&context.extractor);
    out.push_str("(parts)\n");
    out.push_str("                .map(Self)\n");
    out.push_str("                .map_err(");
    out.push_str(&context.rejection_mapper);
    out.push_str("),\n");
    out.push_str("        )\n");
    out.push_str("    }\n");
    out.push_str("}\n\n");
}

/// Emit one unary axum handler for a non-streaming HTTP operation.
fn push_unary_handler(out: &mut String, operation: &Operation, config: &GenerateConfig) {
    let request_context = config.request_context.as_ref();
    let context_opted_in = request_context.is_some_and(|context| context.includes(operation));
    let has_path = operation
        .parameters
        .iter()
        .any(|parameter| parameter.location == ParameterLocation::Path);
    if operation.is_raw_request() {
        push_raw_handler(out, operation, config, has_path);
        return;
    }
    let has_body = operation
        .parameters
        .iter()
        .any(|parameter| parameter.location == ParameterLocation::Body);
    if operation.is_raw_response() {
        push_raw_response_handler(out, operation, config, has_path, has_body);
        return;
    }

    out.push_str("async fn ");
    out.push_str(&operation.name);
    out.push_str("(\n");
    push_fmt!(
        out,
        "    State(state): State<{}>,\n",
        config.http_state_type
    );
    if has_path {
        out.push_str("    Path(path): Path<BTreeMap<String, String>>,\n");
    }
    out.push_str("    Query(query): Query<BTreeMap<String, String>>,\n");
    if context_opted_in {
        out.push_str("    context: GeneratedRequestContext,\n");
    }
    if has_body {
        out.push_str("    Json(body): Json<Value>,\n");
    }
    out.push_str(") -> Response {\n");
    push_fmt!(
        out,
        "    let input_names = declared_input_names({}).expect(\"generated operation input names are present\");\n",
        rust_string_literal(&operation.name)
    );
    out.push_str("    if let Some(response) = reject_undeclared_query(&input_names, &query) {\n");
    out.push_str("        return response;\n");
    out.push_str("    }\n");
    if has_body {
        out.push_str("    if let Some(response) = reject_undeclared_body(&input_names, &body) {\n");
        out.push_str("        return response;\n");
        out.push_str("    }\n");
    }
    push_fmt!(out, "    {}(\n", config.http_dispatch_fn);
    out.push_str("        &state,\n");
    out.push_str("        ");
    out.push_str(&rust_string_literal(&operation.name));
    out.push_str(",\n");
    out.push_str("        GeneratedOperationInput {\n");
    if has_path {
        out.push_str("            path,\n");
    } else {
        out.push_str("            path: BTreeMap::new(),\n");
    }
    out.push_str("            query,\n");
    if has_body {
        out.push_str("            body,\n");
    } else {
        out.push_str("            body: Value::Null,\n");
    }
    out.push_str("        },\n");
    if context_opted_in {
        out.push_str("        Some(&context.0),\n");
    } else if request_context.is_some() {
        out.push_str("        None,\n");
    }
    out.push_str("    )\n");
    out.push_str("    .await\n");
    out.push_str("}\n");
}

/// Emit one raw-request axum handler: the request body arrives as exact
/// bytes with a header map, so consumers can verify signatures over the
/// wire representation. Path/query params still extract normally.
fn push_raw_handler(
    out: &mut String,
    operation: &Operation,
    config: &GenerateConfig,
    has_path: bool,
) {
    let request_context = config.request_context.as_ref();
    let context_opted_in = request_context.is_some_and(|context| context.includes(operation));
    out.push_str("async fn ");
    out.push_str(&operation.name);
    out.push_str("(\n");
    push_fmt!(
        out,
        "    State(state): State<{}>,\n",
        config.http_state_type
    );
    if has_path {
        out.push_str("    Path(path): Path<BTreeMap<String, String>>,\n");
    }
    out.push_str("    Query(query): Query<BTreeMap<String, String>>,\n");
    if context_opted_in {
        out.push_str("    context: GeneratedRequestContext,\n");
    }
    // HeaderMap before Bytes: extractors run in declaration order and the
    // body must be buffered last.
    out.push_str("    headers: HeaderMap,\n");
    out.push_str("    raw_body: Bytes,\n");
    out.push_str(") -> Response {\n");
    push_fmt!(
        out,
        "    let input_names = declared_input_names({}).expect(\"generated operation input names are present\");\n",
        rust_string_literal(&operation.name)
    );
    out.push_str("    if let Some(response) = reject_undeclared_query(&input_names, &query) {\n");
    out.push_str("        return response;\n");
    out.push_str("    }\n");
    out.push_str("    let headers: BTreeMap<String, String> = headers\n");
    out.push_str("        .iter()\n");
    out.push_str("        .filter_map(|(name, value)| {\n");
    out.push_str("            value\n");
    out.push_str("                .to_str()\n");
    out.push_str("                .ok()\n");
    out.push_str("                .map(|value| (name.as_str().to_owned(), value.to_owned()))\n");
    out.push_str("        })\n");
    out.push_str("        .collect();\n");
    push_fmt!(out, "    {}(\n", config.http_raw_dispatch_fn);
    out.push_str("        &state,\n");
    out.push_str("        ");
    out.push_str(&rust_string_literal(&operation.name));
    out.push_str(",\n");
    out.push_str("        GeneratedRawOperationInput {\n");
    if has_path {
        out.push_str("            path,\n");
    } else {
        out.push_str("            path: BTreeMap::new(),\n");
    }
    out.push_str("            query,\n");
    out.push_str("            headers,\n");
    out.push_str("            raw_body: raw_body.to_vec(),\n");
    out.push_str("        },\n");
    if context_opted_in {
        out.push_str("        Some(&context.0),\n");
    } else if request_context.is_some() {
        out.push_str("        None,\n");
    }
    out.push_str("    )\n");
    out.push_str("    .await\n");
    out.push_str("}\n");
}

/// Emit a unary handler that preserves declared typed inputs and returns the
/// consumer dispatcher's exact finite bytes with the declaration's MIME type.
fn push_raw_response_handler(
    out: &mut String,
    operation: &Operation,
    config: &GenerateConfig,
    has_path: bool,
    has_body: bool,
) {
    out.push_str("async fn ");
    out.push_str(&operation.name);
    out.push_str("(\n");
    push_fmt!(
        out,
        "    State(state): State<{}>,\n",
        config.http_state_type
    );
    if has_path {
        out.push_str("    Path(path): Path<BTreeMap<String, String>>,\n");
    }
    out.push_str("    Query(query): Query<BTreeMap<String, String>>,\n");
    if has_body {
        out.push_str("    Json(body): Json<Value>,\n");
    }
    out.push_str(") -> Response {\n");
    push_fmt!(
        out,
        "    let input_names = declared_input_names({}).expect(\"generated operation input names are present\");\n",
        rust_string_literal(&operation.name)
    );
    out.push_str("    if let Some(response) = reject_undeclared_query(&input_names, &query) {\n");
    out.push_str("        return response;\n");
    out.push_str("    }\n");
    if has_body {
        out.push_str("    if let Some(response) = reject_undeclared_body(&input_names, &body) {\n");
        out.push_str("        return response;\n");
        out.push_str("    }\n");
    }
    out.push_str("    let response_body: Vec<u8> = ");
    out.push_str(&config.http_raw_response_dispatch_fn);
    out.push_str("(\n        &state,\n        ");
    out.push_str(&rust_string_literal(&operation.name));
    out.push_str(",\n        GeneratedOperationInput {\n");
    if has_path {
        out.push_str("            path,\n");
    } else {
        out.push_str("            path: BTreeMap::new(),\n");
    }
    out.push_str("            query,\n");
    if has_body {
        out.push_str("            body,\n");
    } else {
        out.push_str("            body: Value::Null,\n");
    }
    out.push_str("        },\n    )\n    .await;\n");
    out.push_str("    Response::builder()\n");
    out.push_str("        .status(200)\n");
    out.push_str("        .header(\"content-type\", ");
    out.push_str(&rust_string_literal(
        operation
            .raw_response_content_type
            .as_deref()
            .expect("validated raw response must declare a Content-Type"),
    ));
    out.push_str(")\n");
    out.push_str("        .body(axum::body::Body::from(response_body))\n");
    out.push_str(
        "        .expect(\"validated raw response Content-Type is a valid HTTP header\")\n",
    );
    out.push_str("}\n");
}

/// Emit the SSE surface: route metadata plus a named runtime binding hook per
/// streaming operation. The handwritten server binds the actual handler, so
/// no duplicate axum route exists in generated code.
fn generate_sse_surface(definition: &ApiDefinition, config: &GenerateConfig) -> String {
    let sse_operations: Vec<&Operation> = http_operations(definition)
        .filter(|operation| operation.is_sse())
        .collect();
    if sse_operations.is_empty() {
        return String::new();
    }
    let state_path = &config.http_state_type;
    let mut out = String::new();
    out.push_str("/// Streaming (SSE) operations declared in the API definition. The\n");
    out.push_str("/// generated surface exposes only this metadata plus the binding hooks\n");
    out.push_str("/// below; the handwritten server supplies the handler.\n");
    out.push_str("#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n");
    out.push_str("pub struct GeneratedSseRoute {\n");
    out.push_str("    pub name: &'static str,\n");
    out.push_str("    pub method: &'static str,\n");
    out.push_str("    pub path: &'static str,\n");
    out.push_str("}\n\n");
    out.push_str("pub const GENERATED_SSE_ROUTES: &[GeneratedSseRoute] = &[\n");
    for operation in &sse_operations {
        out.push_str("    GeneratedSseRoute { name: ");
        out.push_str(&rust_string_literal(&operation.name));
        out.push_str(", method: ");
        out.push_str(&rust_string_literal(operation.method.as_str()));
        out.push_str(", path: ");
        out.push_str(&rust_string_literal(&operation.path));
        out.push_str(" },\n");
    }
    out.push_str("];\n\n");
    for operation in &sse_operations {
        out.push_str("/// Runtime binding hook for the `");
        out.push_str(&operation.name);
        out.push_str("` SSE operation. The handwritten server implements this\n");
        out.push_str("/// binding; generated code does not generate a duplicate route.\n");
        push_fmt!(
            out,
            "pub fn bind_{}(router: Router<{state_path}>) -> Router<{state_path}> {{\n",
            operation.name
        );
        push_fmt!(
            out,
            "    {}bind_runtime_sse_{}(router)\n",
            config.sse_binding_prefix,
            operation.name
        );
        out.push_str("}\n\n");
    }
    out
}

/// Emit one typed HTTP-error module per operation that declares responses.
///
/// The module is deliberately independent of route generation: unary handlers
/// retain their existing dispatch hook, while SSE keeps its existing runtime
/// binding hook. A consumer chooses when to return one of these generated
/// responses before opening a stream or while handling a unary operation.
fn generate_http_error_responses(definition: &ApiDefinition) -> String {
    let mut out = String::new();
    for operation in
        http_operations(definition).filter(|operation| !operation.http_error_responses.is_empty())
    {
        push_http_error_module(&mut out, operation);
    }
    out
}

/// Emit the typed HTTP-error constructors for one declared operation.
fn push_http_error_module(out: &mut String, operation: &Operation) {
    let module_name = format!("{}_http_errors", operation.name);
    push_fmt!(
        out,
        "/// Typed HTTP error responses declared for the `{}` operation.\n",
        operation.name
    );
    push_fmt!(out, "pub mod {module_name} {{\n");
    out.push_str("    use axum::{\n");
    out.push_str("        http::StatusCode,\n");
    out.push_str("        response::{IntoResponse, Response},\n");
    out.push_str("        Json,\n");
    out.push_str("    };\n");
    out.push_str("    use serde::Serialize;\n\n");

    for response in &operation.http_error_responses {
        push_http_error_response(out, response);
    }

    out.push_str("}\n\n");
}

/// Emit one declared typed HTTP response, with private body/status state and a
/// public constructor returning an `IntoResponse` implementation.
fn push_http_error_response(out: &mut String, response: &HttpErrorResponse) {
    let symbol = pascal_case(&response.name);
    let body_type = format!("{symbol}Body");
    let response_type = format!("{symbol}Response");

    out.push_str("    #[derive(Serialize)]\n");
    push_fmt!(out, "    struct {body_type} {{\n");
    for field in &response.fields {
        if !field.required {
            out.push_str("        #[serde(skip_serializing_if = \"Option::is_none\")]\n");
        }
        push_fmt!(
            out,
            "        {}: {},\n",
            field.name,
            http_error_field_type(field)
        );
    }
    out.push_str("    }\n\n");

    push_fmt!(
        out,
        "    /// Typed HTTP response for the declared `{}` error.\n",
        response.name
    );
    push_fmt!(out, "    pub struct {response_type} {{\n");
    out.push_str("        body: ");
    out.push_str(&body_type);
    out.push_str(",\n");
    out.push_str("    }\n\n");

    push_fmt!(out, "    impl IntoResponse for {response_type} {{\n");
    out.push_str("        fn into_response(self) -> Response {\n");
    push_fmt!(
        out,
        "            (StatusCode::from_u16({}).expect(\"validated HTTP error status\"), Json(self.body)).into_response()\n",
        response.status
    );
    out.push_str("        }\n");
    out.push_str("    }\n\n");

    push_fmt!(
        out,
        "    /// Construct the declared {} `{}` HTTP response.\n",
        response.status,
        response.name
    );
    out.push_str("    pub fn ");
    out.push_str(&response.name);
    out.push('(');
    let mut first = true;
    for field in response
        .fields
        .iter()
        .filter(|field| field.constant.is_none())
    {
        if !first {
            out.push_str(", ");
        }
        first = false;
        push_fmt!(out, "{}: {}", field.name, http_error_field_type(field));
    }
    out.push_str(") -> ");
    out.push_str(&response_type);
    out.push_str(" {\n");
    out.push_str("        ");
    out.push_str(&response_type);
    out.push_str(" {\n");
    out.push_str("            body: ");
    out.push_str(&body_type);
    out.push_str(" {\n");
    for field in &response.fields {
        out.push_str("                ");
        out.push_str(&field.name);
        if let Some(constant) = &field.constant {
            out.push_str(": ");
            out.push_str(&rust_string_literal(constant));
            out.push_str(".to_owned()");
        }
        out.push_str(",\n");
    }
    out.push_str("            },\n");
    out.push_str("        }\n");
    out.push_str("    }\n\n");
}

/// Return the emitted Rust field type for the closed v1 error-field model.
const fn http_error_field_type(field: &hydra_core::HttpErrorField) -> &'static str {
    if field.required {
        "String"
    } else {
        "Option<String>"
    }
}

/// Emit the `GeneratedRawOperationInput` struct, present only when the
/// definition contains raw-request operations.
///
/// The emitted doc notes the header-map contract: names lowercased,
/// non-UTF-8 values dropped, repeated headers last-wins.
fn push_raw_input_struct(out: &mut String) {
    out.push_str("/// Input for raw-request operations: the exact raw body bytes\n");
    out.push_str("/// and a header map, for consumers that verify signatures over\n");
    out.push_str("/// the request as received.\n");
    out.push_str("///\n");
    out.push_str("/// Header contract: names are lowercase (HTTP canonical form),\n");
    out.push_str("/// values must be UTF-8 (non-UTF-8 values are dropped), and\n");
    out.push_str("/// repeated headers collapse to the last value.\n");
    out.push_str("#[derive(Debug, Clone, Default, PartialEq, Eq)]\n");
    out.push_str("pub struct GeneratedRawOperationInput {\n");
    out.push_str("    pub path: BTreeMap<String, String>,\n");
    out.push_str("    pub query: BTreeMap<String, String>,\n");
    out.push_str("    pub headers: BTreeMap<String, String>,\n");
    out.push_str("    pub raw_body: Vec<u8>,\n");
    out.push_str("}\n\n");
}

fn http_operations(definition: &ApiDefinition) -> impl Iterator<Item = &Operation> {
    definition.operations.iter().filter(|o| o.generates_http())
}

// ── MCP surface ────────────────────────────────────────────────────────────

fn generate_mcp(definition: &ApiDefinition) -> String {
    let tools: Vec<_> = definition
        .operations
        .iter()
        .filter(|operation| operation.generates_mcp() && !operation.is_sse())
        .map(|operation| {
            let mut required = Vec::new();
            let mut properties = serde_json::Map::new();
            for parameter in &operation.parameters {
                if parameter.required {
                    required.push(parameter.name.clone());
                }
                let property = if parameter.ty == hydra_core::ParameterType::Json {
                    // Declared JSON Schema subtree, verbatim. The parameter
                    // description is merged in only when the subtree does
                    // not carry its own `description` — a schema-level
                    // description wins, preserving verbatim embedding as
                    // the primary contract.
                    let mut subtree = parameter
                        .schema
                        .clone()
                        .unwrap_or_else(|| json!({"type": "object"}));
                    if let Some(object) = subtree.as_object_mut() {
                        object
                            .entry("description".to_owned())
                            .or_insert_with(|| json!(parameter.description));
                    }
                    subtree
                } else {
                    json!({
                        "type": parameter.ty.json_schema_type(),
                        "description": parameter.description,
                    })
                };
                properties.insert(parameter.name.clone(), property);
            }
            let mut tool = json!({
                "name": operation.name,
                "description": operation.description,
                "inputSchema": {
                    "type": "object",
                    "properties": properties,
                    "required": required,
                    "additionalProperties": false,
                },
            });
            if let (Some(schema_name), Some(object)) =
                (&operation.output_schema, tool.as_object_mut())
            {
                object.insert(
                    "outputSchema".to_owned(),
                    mcp_output_schema(&definition.models, schema_name),
                );
            }
            tool
        })
        .collect();

    // Parameter-location metadata so MCP adapters can route tool arguments
    // into path/query/body without inferring anything from names.
    let locations: serde_json::Map<String, Value> = definition
        .operations
        .iter()
        .filter(|operation| operation.generates_mcp() && !operation.is_sse())
        .map(|operation| {
            let params: serde_json::Map<String, Value> = operation
                .parameters
                .iter()
                .map(|parameter| {
                    (
                        parameter.name.clone(),
                        json!(match parameter.location {
                            ParameterLocation::Path => "path",
                            ParameterLocation::Query => "query",
                            ParameterLocation::Body => "body",
                        }),
                    )
                })
                .collect();
            (operation.name.clone(), Value::Object(params))
        })
        .collect();

    let value = json!({ "tools": tools, "locations": locations });
    let mut out = serde_json::to_string_pretty(&value).expect("serializing MCP JSON cannot fail");
    out.push('\n');
    out
}

// ── Declared response models ───────────────────────────────────────────────

/// Normalize every declared model once, recursively closing object schemas.
fn normalized_models(definition: &ApiDefinition) -> BTreeMap<String, Value> {
    definition
        .models
        .iter()
        .map(|(name, schema)| (name.clone(), normalize_model_schema(schema)))
        .collect()
}

/// Apply the declared closure rule: an object schema that does not explicitly
/// set `additionalProperties: true` is emitted with `additionalProperties:
/// false`. Free-form `{}` stays `{}`.
fn normalize_model_schema(schema: &Value) -> Value {
    let Some(object) = schema.as_object() else {
        return schema.clone();
    };
    let mut normalized = serde_json::Map::new();
    for (keyword, value) in object {
        let value = match keyword.as_str() {
            "properties" => value.as_object().map_or_else(
                || value.clone(),
                |properties| {
                    Value::Object(
                        properties
                            .iter()
                            .map(|(name, schema)| (name.clone(), normalize_model_schema(schema)))
                            .collect(),
                    )
                },
            ),
            "items" => normalize_model_schema(value),
            _ => value.clone(),
        };
        normalized.insert(keyword.clone(), value);
    }
    let object_schema = normalized
        .get("type")
        .is_some_and(|types| schema_type_includes(types, "object"))
        || normalized.contains_key("properties");
    if object_schema && !normalized.contains_key("additionalProperties") {
        normalized.insert("additionalProperties".to_owned(), Value::Bool(false));
    }
    Value::Object(normalized)
}

fn schema_type_includes(types: &Value, kind: &str) -> bool {
    match types {
        Value::String(value) => value == kind,
        Value::Array(values) => values.iter().any(|value| value.as_str() == Some(kind)),
        _ => false,
    }
}

/// Return the model name from an exact `#/models/<Name>` reference.
fn model_ref_target(reference: &str) -> Option<&str> {
    reference.strip_prefix("#/models/")
}

/// Collect every `#/models/<Name>` reference in a schema subtree.
fn collect_model_refs(schema: &Value, refs: &mut BTreeSet<String>) {
    match schema {
        Value::Object(object) => {
            if let Some(reference) = object.get("$ref").and_then(Value::as_str)
                && let Some(target) = model_ref_target(reference)
            {
                refs.insert(target.to_owned());
            }
            for (keyword, value) in object {
                if keyword == "$ref" {
                    continue;
                }
                collect_model_refs(value, refs);
            }
        }
        Value::Array(values) => {
            for value in values {
                collect_model_refs(value, refs);
            }
        }
        _ => {}
    }
}

/// Transitive closure of declared models reachable from `roots`.
fn model_closure(
    models: &BTreeMap<String, ModelSchema>,
    roots: impl IntoIterator<Item = String>,
) -> BTreeSet<String> {
    let mut closure = BTreeSet::new();
    let mut pending: Vec<String> = roots.into_iter().collect();
    while let Some(name) = pending.pop() {
        if !closure.insert(name.clone()) {
            continue;
        }
        let Some(schema) = models.get(&name) else {
            continue;
        };
        let mut refs = BTreeSet::new();
        collect_model_refs(schema, &mut refs);
        pending.extend(refs);
    }
    closure
}

/// Rewrite `#/models/<Name>` references to `#/$defs/<Name>`.
fn rewrite_model_refs(schema: &Value) -> Value {
    match schema {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(keyword, value)| {
                    if keyword == "$ref"
                        && let Some(reference) = value.as_str()
                        && let Some(target) = model_ref_target(reference)
                    {
                        return (keyword.clone(), Value::String(format!("#/$defs/{target}")));
                    }
                    (keyword.clone(), rewrite_model_refs(value))
                })
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(rewrite_model_refs).collect()),
        _ => schema.clone(),
    }
}

/// Build the self-contained draft 2020-12 `outputSchema` for one tool.
///
/// A model with no references is emitted inline. A model whose closure spans
/// more than one declared model, or whose own schema contains any reference
/// (including a self-reference), is emitted as a root `$ref` plus sorted
/// `$defs`, with every reference rewritten into the definitions namespace.
fn mcp_output_schema(models: &BTreeMap<String, ModelSchema>, root: &str) -> Value {
    let closure = model_closure(models, [root.to_owned()]);
    let normalized: BTreeMap<String, Value> = closure
        .iter()
        .filter_map(|name| {
            models
                .get(name)
                .map(|schema| (name.clone(), normalize_model_schema(schema)))
        })
        .collect();
    let root_has_refs = normalized.get(root).is_some_and(|schema| {
        let mut refs = BTreeSet::new();
        collect_model_refs(schema, &mut refs);
        !refs.is_empty()
    });
    if closure.len() == 1 && !root_has_refs {
        let root_schema = normalized
            .get(root)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut output = root_schema;
        output.insert(
            "$schema".to_owned(),
            Value::String(JSON_SCHEMA_DRAFT_2020_12.to_owned()),
        );
        return Value::Object(output);
    }
    let defs: serde_json::Map<String, Value> = closure
        .iter()
        .filter_map(|name| {
            normalized
                .get(name)
                .map(|schema| (name.clone(), rewrite_model_refs(schema)))
        })
        .collect();
    json!({
        "$schema": JSON_SCHEMA_DRAFT_2020_12,
        "$ref": format!("#/$defs/{root}"),
        "$defs": Value::Object(defs),
    })
}

// ── Contract document surface ──────────────────────────────────────────────

/// Generate the contract document shared by the opt-in `describe` surfaces.
///
/// One object per operation in stable order (operation name, then parameter
/// name). `surfaces` reports the declared allowlist verbatim when present,
/// otherwise the effective generated surfaces. `output_type` is a declared
/// name only — no schema is inferred from it.
fn generate_contract(definition: &ApiDefinition) -> String {
    let mut operations: Vec<&Operation> = definition.operations.iter().collect();
    operations.sort_by(|left, right| left.name.cmp(&right.name));
    let operations: Vec<Value> = operations
        .into_iter()
        .map(|operation| {
            let mut parameters: Vec<&Parameter> = operation.parameters.iter().collect();
            parameters.sort_by(|left, right| left.name.cmp(&right.name));
            let parameters: Vec<Value> = parameters
                .into_iter()
                .map(|parameter| {
                    let mut value = json!({
                        "name": parameter.name,
                        "description": parameter.description,
                        "type": parameter.ty,
                        "required": parameter.required,
                        "location": parameter.location,
                    });
                    if let (Some(schema), Some(object)) = (&parameter.schema, value.as_object_mut())
                    {
                        object.insert("schema".to_owned(), schema.clone());
                    }
                    value
                })
                .collect();
            let mut value = json!({
                "name": operation.name,
                "description": operation.description,
                "method": operation.method.as_str(),
                "path": operation.path,
                "read": operation.read,
                "output_type": operation.output_type,
                "parameters": parameters,
                "delivery": operation.delivery,
                "surfaces": contract_surfaces(operation),
                "cli_command": operation.cli_command,
                "http_error_responses": operation.http_error_responses,
            });
            if let (Some(schema), Some(object)) = (&operation.output_schema, value.as_object_mut())
            {
                object.insert("output_schema".to_owned(), json!(schema));
            }
            value
        })
        .collect();
    let mut document = serde_json::Map::new();
    let models = normalized_models(definition);
    if !models.is_empty() {
        document.insert("models".to_owned(), json!(models));
    }
    document.insert("operations".to_owned(), json!(operations));
    let mut out = serde_json::to_string_pretty(&Value::Object(document))
        .expect("serializing the contract document cannot fail");
    out.push('\n');
    out
}

/// Contract surface names: the declared allowlist verbatim when present,
/// otherwise the effective generated surfaces in canonical order.
fn contract_surfaces(operation: &Operation) -> Vec<&'static str> {
    if let Some(surfaces) = &operation.surfaces {
        return surfaces
            .iter()
            .map(|surface| surface_name(*surface))
            .collect();
    }
    let mut effective = Vec::new();
    if operation.generates_http() {
        effective.push("http");
    }
    if operation.generates_cli() {
        effective.push("cli");
    }
    if operation.generates_mcp() && !operation.is_sse() {
        effective.push("mcp");
    }
    if operation.generates_ts_client() {
        effective.push("ts_client");
    }
    effective
}

const fn surface_name(surface: Surface) -> &'static str {
    match surface {
        Surface::Http => "http",
        Surface::Cli => "cli",
        Surface::Mcp => "mcp",
        Surface::TsClient => "ts_client",
    }
}

// ── TypeScript client surface ──────────────────────────────────────────────

/// Generate a zero-runtime-dependency, fetch-based TypeScript client.
///
/// The client intentionally keeps the operation definition visible in the
/// emitted code: path/query/body placement comes from the declared parameter
/// locations, and the generated method names and wire keys are derived only
/// from the explicit operation/parameter names. Named output models remain
/// opaque records because the Hydra definition carries output type names but
/// not their domain schemas; a consumer can refine those aliases at its own
/// boundary without making the generator invent fields.
fn generate_ts_client(definition: &ApiDefinition, config: &GenerateConfig) -> String {
    assert!(
        validate_ts_client_generation(definition, config).is_ok(),
        "invalid TypeScript client generation configuration or identifier collision"
    );
    let operations: Vec<&Operation> = definition
        .operations
        .iter()
        .filter(|operation| operation.generates_ts_client())
        .collect();
    let has_sse = operations.iter().any(|operation| operation.is_sse());
    let mut out = generated_header("TypeScript fetch client generated from the API definition");
    out.push_str("/*\n");
    out.push_str(" * Runtime dependencies: none. This module uses the platform fetch API.\n");
    out.push_str(" * i64/i32-like values are represented as number; consumers that need\n");
    out.push_str(" * exact 64-bit integer precision must validate or replace that alias.\n");
    out.push_str(" */\n\n");
    out.push_str("export type JsonValue =\n");
    out.push_str("  | null\n");
    out.push_str("  | boolean\n");
    out.push_str("  | number\n");
    out.push_str("  | string\n");
    out.push_str("  | JsonValue[]\n");
    out.push_str("  | { [key: string]: JsonValue };\n\n");

    let declared_models = ts_reachable_models(definition, &operations);
    push_ts_declared_models(&mut out, &definition.models, &declared_models);
    let mut opaque_types = ts_named_output_types(&operations, &config.ts_client_name);
    opaque_types.retain(|name| !declared_models.contains(name));
    push_ts_named_output_types(&mut out, opaque_types);

    out.push_str("/** Construction options for the generated client. */\n");
    out.push_str("export interface ClientOptions {\n");
    out.push_str("  /** Absolute service URL, with an optional path prefix. */\n");
    out.push_str("  baseUrl: string;\n");
    out.push_str("  /** Optional deployment-wide bearer token. */\n");
    out.push_str("  token?: string;\n");
    out.push_str("  /** Injectable fetch for tests, Node adapters, and custom transports. */\n");
    out.push_str("  fetch?: typeof globalThis.fetch;\n");
    out.push_str("}\n\n");
    out.push_str("/** Structured error returned for a non-2xx HTTP response. */\n");
    out.push_str("export class ApiError extends Error {\n");
    out.push_str("  readonly status: number;\n");
    out.push_str("  readonly body: unknown;\n\n");
    out.push_str("  constructor(status: number, body: unknown) {\n");
    out.push_str("    super(`HTTP ${status}`);\n");
    out.push_str("    this.name = \"ApiError\";\n");
    out.push_str("    this.status = status;\n");
    out.push_str("    this.body = body;\n");
    out.push_str("  }\n");
    out.push_str("}\n\n");

    if has_sse {
        push_ts_sse_runtime(&mut out);
    }

    for operation in &operations {
        push_ts_operation_types(&mut out, operation);
    }

    push_fmt!(
        out,
        "/** Typed fetch client for the operations declared by this project. */\nexport class {} {{\n",
        config.ts_client_name
    );
    out.push_str("  private readonly baseUrl: string;\n");
    out.push_str("  private readonly token?: string;\n");
    out.push_str("  private readonly fetchImpl: typeof globalThis.fetch;\n\n");
    out.push_str("  constructor(options: ClientOptions) {\n");
    out.push_str("    this.baseUrl = options.baseUrl.replace(/\\/+$/, \"\");\n");
    out.push_str("    this.token = options.token;\n");
    out.push_str("    this.fetchImpl = options.fetch ?? globalThis.fetch.bind(globalThis);\n");
    out.push_str("  }\n\n");

    for operation in &operations {
        push_ts_operation_method(&mut out, operation);
    }
    out.push_str("  private makeUrl(path: string): URL {\n");
    out.push_str("    return new URL(`${this.baseUrl}${path}`);\n");
    out.push_str("  }\n\n");
    out.push_str("  private async request<T>(url: URL, init: RequestInit): Promise<T> {\n");
    out.push_str("    const headers = new Headers(init.headers);\n");
    out.push_str("    headers.set(\"accept\", \"application/json\");\n");
    out.push_str("    if (init.body !== undefined && !headers.has(\"content-type\")) {\n");
    out.push_str("      headers.set(\"content-type\", \"application/json\");\n");
    out.push_str("    }\n");
    out.push_str("    if (this.token !== undefined) {\n");
    out.push_str("      headers.set(\"authorization\", `Bearer ${this.token}`);\n");
    out.push_str("    }\n");
    out.push_str("    const response = await this.fetchImpl(url, { ...init, headers });\n");
    out.push_str("    const text = await response.text();\n");
    out.push_str("    let body: unknown = undefined;\n");
    out.push_str("    if (text.length > 0) {\n");
    out.push_str("      try {\n");
    out.push_str("        body = JSON.parse(text) as unknown;\n");
    out.push_str("      } catch {\n");
    out.push_str("        body = text;\n");
    out.push_str("      }\n");
    out.push_str("    }\n");
    out.push_str("    if (!response.ok) {\n");
    out.push_str("      throw new ApiError(response.status, body);\n");
    out.push_str("    }\n");
    out.push_str("    return body as T;\n");
    out.push_str("  }\n");

    if has_sse {
        push_ts_open_sse(&mut out);
    }

    out.push_str("}\n");
    out
}

/// Emit the shared streaming runtime after the generated `ApiError` class.
fn push_ts_sse_runtime(out: &mut String) {
    out.push_str(SSE_TS_RUNTIME);
    out.push('\n');
}

/// Emit the private fetch bridge used by every generated SSE method.
fn push_ts_open_sse(out: &mut String) {
    out.push_str("\n  private openSse(\n");
    out.push_str("    url: URL,\n");
    out.push_str("    init: RequestInit,\n");
    out.push_str("    signal?: AbortSignal,\n");
    out.push_str("  ): AsyncIterable<SseFrame> {\n");
    out.push_str("    const headers = new Headers(init.headers);\n");
    out.push_str("    if (this.token !== undefined) {\n");
    out.push_str("      headers.set(\"authorization\", `Bearer ${this.token}`);\n");
    out.push_str("    }\n");
    out.push_str("    return new SseStream(\n");
    out.push_str("      (controllerSignal) => this.fetchImpl(url, { ...init, headers, signal: controllerSignal }),\n");
    out.push_str("      signal,\n");
    out.push_str("    );\n");
    out.push_str("  }\n");
}

/// Declared models reachable from the operations that generate the
/// TypeScript client, whether through `output_schema` or through an
/// `output_type` label that names a declared model.
fn ts_reachable_models(definition: &ApiDefinition, operations: &[&Operation]) -> BTreeSet<String> {
    let mut roots = BTreeSet::new();
    for operation in operations {
        if let Some(model) = &operation.output_schema
            && definition.models.contains_key(model)
        {
            roots.insert(model.clone());
        }
        if !operation.is_sse() {
            let mut names = BTreeSet::new();
            collect_named_output_types(operation.output_type.trim(), &mut names);
            for name in names {
                if definition.models.contains_key(&name) {
                    roots.insert(name);
                }
            }
        }
    }
    model_closure(&definition.models, roots)
}

/// Emit deterministic named declarations for the emitted declared models,
/// sorted by model name.
fn push_ts_declared_models(
    out: &mut String,
    models: &BTreeMap<String, ModelSchema>,
    names: &BTreeSet<String>,
) {
    for name in names {
        let Some(schema) = models.get(name) else {
            continue;
        };
        let schema = normalize_model_schema(schema);
        push_fmt!(out, "/** Declared response model `{name}`. */\n");
        let nullable = schema
            .get("type")
            .is_some_and(|types| schema_type_includes(types, "null"));
        if schema.get("type").and_then(Value::as_str) == Some("object") && !nullable {
            push_ts_model_interface(out, name, &schema);
        } else {
            push_fmt!(
                out,
                "export type {name} = {};\n",
                ts_model_type(&schema).text
            );
        }
        out.push('\n');
    }
}

fn push_ts_model_interface(out: &mut String, name: &str, schema: &Value) {
    push_fmt!(out, "export interface {name} {{\n");
    let required = required_properties(schema);
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (property, property_schema) in properties {
            push_fmt!(
                out,
                "  {}{}: {};\n",
                ts_property_key(property),
                if required.contains(property.as_str()) {
                    ""
                } else {
                    "?"
                },
                ts_model_type(property_schema).text
            );
        }
    }
    if schema.get("additionalProperties").and_then(Value::as_bool) == Some(true) {
        let has_properties = schema
            .get("properties")
            .and_then(Value::as_object)
            .is_some_and(|properties| !properties.is_empty());
        // A pure open object can index as JsonValue. A mixed open object
        // cannot: TypeScript interface properties are not all assignable to
        // JsonValue (nested interfaces and optional `undefined` are not), so
        // the index signature uses `unknown` and still admits extra keys.
        out.push_str(if has_properties {
            "  [key: string]: unknown;\n"
        } else {
            "  [key: string]: JsonValue;\n"
        });
    }
    out.push_str("}\n");
}

fn required_properties(schema: &Value) -> BTreeSet<&str> {
    schema
        .as_object()
        .map_or_else(BTreeSet::new, required_properties_from_object)
}

fn required_properties_from_object(object: &serde_json::Map<String, Value>) -> BTreeSet<&str> {
    object
        .get("required")
        .and_then(Value::as_array)
        .map_or_else(BTreeSet::new, |values| {
            values.iter().filter_map(Value::as_str).collect()
        })
}

/// Project one declared-model schema node to a TypeScript type expression.
fn ts_model_type(schema: &Value) -> TsTypeExpression {
    let Some(object) = schema.as_object() else {
        return TsTypeExpression::primary("JsonValue".to_owned());
    };
    if object.is_empty() {
        return TsTypeExpression::primary("JsonValue".to_owned());
    }
    if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
        return model_ref_target(reference).map_or_else(
            || TsTypeExpression::primary("JsonValue".to_owned()),
            |target| TsTypeExpression::primary(target.to_owned()),
        );
    }
    if let Some(values) = object.get("enum").and_then(Value::as_array) {
        return join_ts_types(
            values
                .iter()
                .map(|value| TsTypeExpression::primary(ts_json_literal(value))),
            TsTypePrecedence::Union,
            " | ",
        );
    }
    let nullable = object
        .get("type")
        .is_some_and(|types| schema_type_includes(types, "null"));
    let base = match object.get("type") {
        Some(Value::String(kind)) => ts_model_kind(object, kind),
        Some(Value::Array(kinds)) => join_ts_types(
            kinds
                .iter()
                .filter_map(Value::as_str)
                .filter(|kind| *kind != "null")
                .map(|kind| ts_model_kind(object, kind)),
            TsTypePrecedence::Union,
            " | ",
        ),
        _ => TsTypeExpression::primary("JsonValue".to_owned()),
    };
    if nullable {
        join_ts_types(
            [base, TsTypeExpression::primary("null".to_owned())],
            TsTypePrecedence::Union,
            " | ",
        )
    } else {
        base
    }
}

fn ts_model_kind(object: &serde_json::Map<String, Value>, kind: &str) -> TsTypeExpression {
    match kind {
        "string" => TsTypeExpression::primary("string".to_owned()),
        "integer" | "number" => TsTypeExpression::primary("number".to_owned()),
        "boolean" => TsTypeExpression::primary("boolean".to_owned()),
        "null" => TsTypeExpression::primary("null".to_owned()),
        "array" => {
            let item = object.get("items").map_or_else(
                || "JsonValue".to_owned(),
                |items| {
                    let expression = ts_model_type(items);
                    if expression.precedence == TsTypePrecedence::Union {
                        format!("({})", expression.text)
                    } else {
                        expression.text
                    }
                },
            );
            TsTypeExpression::primary(format!("{item}[]"))
        }
        "object" => {
            let required = required_properties_from_object(object);
            let mut fields = Vec::new();
            if let Some(properties) = object.get("properties").and_then(Value::as_object) {
                for (name, property_schema) in properties {
                    fields.push(format!(
                        "{}{}: {}",
                        ts_property_key(name),
                        if required.contains(name.as_str()) {
                            ""
                        } else {
                            "?"
                        },
                        ts_model_type(property_schema).text
                    ));
                }
            }
            if object.get("additionalProperties").and_then(Value::as_bool) == Some(true) {
                let index_type = if fields.is_empty() {
                    "JsonValue"
                } else {
                    "unknown"
                };
                fields.push(format!("[key: string]: {index_type}"));
            }
            TsTypeExpression::primary(format!("{{ {} }}", fields.join("; ")))
        }
        _ => TsTypeExpression::primary("JsonValue".to_owned()),
    }
}

/// Emit the TypeScript input/result aliases for one operation.
fn push_ts_operation_types(out: &mut String, operation: &Operation) {
    let prefix = pascal_case(&operation.name);
    push_fmt!(out, "/** {} */\n", operation.description);
    push_fmt!(out, "export interface {prefix}Params {{\n");
    for parameter in &operation.parameters {
        push_fmt!(
            out,
            "  {}{}: {};\n",
            parameter.name,
            if parameter.required { "" } else { "?" },
            ts_parameter_type(parameter)
        );
    }
    out.push_str("}\n\n");
    if operation.is_sse() {
        if let Some(model) = &operation.output_schema {
            push_fmt!(
                out,
                "/** SSE payload declared as `{}` with schema `{model}`. */\nexport type {prefix}Event = {model};\n\n",
                operation.output_type
            );
        }
        return;
    }
    let (annotation, result_type) = operation.output_schema.as_ref().map_or_else(
        || (String::new(), ts_output_type(&operation.output_type)),
        |model| (format!(" with schema `{model}`"), model.clone()),
    );
    push_fmt!(
        out,
        "/** Result type declared as `{}`{annotation}. */\nexport type {prefix}Result = {result_type};\n\n",
        operation.output_type
    );
}

/// Emit one client method, preserving each parameter's declared wire location.
fn push_ts_operation_method(out: &mut String, operation: &Operation) {
    if operation.is_sse() {
        push_ts_sse_operation_method(out, operation);
        return;
    }
    let prefix = pascal_case(&operation.name);
    let method_name = camel_case(&operation.name);
    let has_parameters = !operation.parameters.is_empty();
    let all_optional = operation
        .parameters
        .iter()
        .all(|parameter| !parameter.required);
    let signature = if !has_parameters {
        String::new()
    } else if all_optional {
        format!("params: {prefix}Params = {{}}")
    } else {
        format!("params: {prefix}Params")
    };
    push_fmt!(
        out,
        "  /** {} */\n  async {method_name}({signature}): Promise<{prefix}Result> {{\n",
        operation.description
    );
    let path_expression = ts_path_expression(operation);
    push_fmt!(out, "    const url = this.makeUrl({path_expression});\n");
    for parameter in operation
        .parameters
        .iter()
        .filter(|parameter| parameter.location == ParameterLocation::Query)
    {
        push_fmt!(
            out,
            "    if (params.{} !== undefined) {{\n      url.searchParams.set({}, String(params.{}));\n    }}\n",
            parameter.name,
            ts_string_literal(&parameter.name),
            parameter.name
        );
    }
    out.push_str("    return this.request(url, {\n");
    push_fmt!(
        out,
        "      method: {},\n",
        ts_string_literal(operation.method.as_str())
    );
    let body_parameters: Vec<&Parameter> = operation
        .parameters
        .iter()
        .filter(|parameter| parameter.location == ParameterLocation::Body)
        .collect();
    if !body_parameters.is_empty() {
        out.push_str("      body: JSON.stringify({\n");
        for parameter in body_parameters {
            push_fmt!(
                out,
                "        {}: params.{},\n",
                ts_string_literal(&parameter.name),
                parameter.name
            );
        }
        out.push_str("      }),\n");
    }
    out.push_str("    });\n");
    out.push_str("  }\n\n");
}

/// Emit one SSE client method. The declared parameter locations map to the
/// same explicit path/query handling as unary operations; the response is an
/// async iterable of uninterpreted framing records rather than a JSON body.
fn push_ts_sse_operation_method(out: &mut String, operation: &Operation) {
    let prefix = pascal_case(&operation.name);
    let method_name = camel_case(&operation.name);
    let has_parameters = !operation.parameters.is_empty();
    let all_optional = operation
        .parameters
        .iter()
        .all(|parameter| !parameter.required);
    let params_signature = if !has_parameters {
        String::new()
    } else if all_optional {
        format!("params: {prefix}Params = {{}}")
    } else {
        format!("params: {prefix}Params")
    };
    let separator = if params_signature.is_empty() {
        ""
    } else {
        ", "
    };
    push_fmt!(
        out,
        "  /** {} */\n  {method_name}({params_signature}{separator}options: {{ signal?: AbortSignal }} = {{}}): AsyncIterable<SseFrame> {{\n",
        operation.description
    );
    let path_expression = ts_path_expression(operation);
    push_fmt!(out, "    const url = this.makeUrl({path_expression});\n");
    for parameter in operation
        .parameters
        .iter()
        .filter(|parameter| parameter.location == ParameterLocation::Query)
    {
        push_fmt!(
            out,
            "    if (params.{} !== undefined) {{\n      url.searchParams.set({}, String(params.{}));\n    }}\n",
            parameter.name,
            ts_string_literal(&parameter.name),
            parameter.name
        );
    }
    out.push_str("    return this.openSse(\n");
    out.push_str("      url,\n");
    out.push_str("      { method: \"GET\", headers: { accept: \"text/event-stream\" } },\n");
    out.push_str("      options.signal,\n");
    out.push_str("    );\n");
    out.push_str("  }\n\n");
}

/// Build a TypeScript expression for a path, encoding every declared path
/// parameter instead of guessing from a path segment's spelling.
fn ts_path_expression(operation: &Operation) -> String {
    let mut expression = String::new();
    let mut cursor = 0;
    while let Some(relative_open) = operation.path[cursor..].find('{') {
        let open = cursor + relative_open;
        let Some(relative_close) = operation.path[open..].find('}') else {
            break;
        };
        let close = open + relative_close;
        if open > cursor {
            expression.push_str(" + ");
            expression.push_str(&ts_string_literal(&operation.path[cursor..open]));
        }
        let name = &operation.path[open + 1..close];
        expression.push_str(" + encodeURIComponent(String(params.");
        expression.push_str(name);
        expression.push_str("))");
        cursor = close + 1;
    }
    if cursor < operation.path.len() {
        expression.push_str(" + ");
        expression.push_str(&ts_string_literal(&operation.path[cursor..]));
    }
    if expression.is_empty() {
        ts_string_literal(&operation.path)
    } else {
        expression.trim_start_matches(" + ").to_owned()
    }
}

/// Convert a declared parameter to a TypeScript type. JSON parameters use
/// their explicit JSON Schema; no shape is inferred from the parameter name.
fn ts_parameter_type(parameter: &Parameter) -> String {
    if parameter.ty == hydra_core::ParameterType::Json {
        parameter
            .schema
            .as_ref()
            .map_or_else(|| "JsonValue".to_owned(), ts_schema_type)
    } else {
        ts_scalar_type(parameter.ty)
    }
}

fn ts_scalar_type(parameter_type: hydra_core::ParameterType) -> String {
    match parameter_type {
        hydra_core::ParameterType::String => "string".to_owned(),
        hydra_core::ParameterType::U32 => "number".to_owned(),
        hydra_core::ParameterType::Bool => "boolean".to_owned(),
        hydra_core::ParameterType::Json => "JsonValue".to_owned(),
    }
}

/// Project the supported JSON Schema subset to a deterministic inline type.
fn ts_schema_type(schema: &Value) -> String {
    ts_schema_expression(schema).text
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum TsTypePrecedence {
    Union,
    Intersection,
    Primary,
}

#[derive(Debug)]
struct TsTypeExpression {
    text: String,
    precedence: TsTypePrecedence,
}

impl TsTypeExpression {
    const fn primary(text: String) -> Self {
        Self {
            text,
            precedence: TsTypePrecedence::Primary,
        }
    }

    fn as_operand(&self, parent: TsTypePrecedence) -> String {
        if self.precedence < parent {
            format!("({})", self.text)
        } else {
            self.text.clone()
        }
    }
}

fn join_ts_types(
    expressions: impl IntoIterator<Item = TsTypeExpression>,
    precedence: TsTypePrecedence,
    separator: &str,
) -> TsTypeExpression {
    let expressions = expressions.into_iter().collect::<Vec<_>>();
    if expressions.len() == 1 {
        return expressions
            .into_iter()
            .next()
            .expect("one expression must be present");
    }
    TsTypeExpression {
        text: expressions
            .iter()
            .map(|expression| expression.as_operand(precedence))
            .collect::<Vec<_>>()
            .join(separator),
        precedence,
    }
}

fn ts_schema_expression(schema: &Value) -> TsTypeExpression {
    if let Some(one_of) = schema.get("oneOf").and_then(Value::as_array) {
        return join_ts_types(
            one_of.iter().map(ts_schema_expression),
            TsTypePrecedence::Union,
            " | ",
        );
    }
    if let Some(any_of) = schema.get("anyOf").and_then(Value::as_array) {
        return join_ts_types(
            any_of.iter().map(ts_schema_expression),
            TsTypePrecedence::Union,
            " | ",
        );
    }
    if let Some(all_of) = schema.get("allOf").and_then(Value::as_array) {
        return join_ts_types(
            all_of.iter().map(ts_schema_expression),
            TsTypePrecedence::Intersection,
            " & ",
        );
    }
    if let Some(value) = schema.get("const") {
        return TsTypeExpression::primary(ts_json_literal(value));
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        return join_ts_types(
            values
                .iter()
                .map(|value| TsTypeExpression::primary(ts_json_literal(value))),
            TsTypePrecedence::Union,
            " | ",
        );
    }
    let nullable = schema
        .get("nullable")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || schema
            .get("type")
            .and_then(Value::as_array)
            .is_some_and(|types| types.iter().any(|kind| kind.as_str() == Some("null")));
    let mut type_expression = match schema.get("type") {
        Some(Value::String(kind)) => ts_schema_kind(schema, kind),
        Some(Value::Array(kinds)) => join_ts_types(
            kinds
                .iter()
                .filter_map(Value::as_str)
                .filter(|kind| *kind != "null")
                .map(|kind| ts_schema_kind(schema, kind)),
            TsTypePrecedence::Union,
            " | ",
        ),
        _ => TsTypeExpression::primary("unknown".to_owned()),
    };
    if type_expression.text.is_empty() {
        type_expression = TsTypeExpression::primary("unknown".to_owned());
    }
    if nullable {
        type_expression = join_ts_types(
            [
                type_expression,
                TsTypeExpression::primary("null".to_owned()),
            ],
            TsTypePrecedence::Union,
            " | ",
        );
    }
    type_expression
}

fn ts_schema_kind(schema: &Value, kind: &str) -> TsTypeExpression {
    match kind {
        "string" => TsTypeExpression::primary("string".to_owned()),
        "integer" | "number" => TsTypeExpression::primary("number".to_owned()),
        "boolean" => TsTypeExpression::primary("boolean".to_owned()),
        "null" => TsTypeExpression::primary("null".to_owned()),
        "array" => schema.get("items").map_or_else(
            || TsTypeExpression::primary("Array<unknown>".to_owned()),
            |items| TsTypeExpression::primary(format!("Array<{}>", ts_schema_type(items))),
        ),
        "object" => {
            let mut fields = Vec::new();
            if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
                let required = schema
                    .get("required")
                    .and_then(Value::as_array)
                    .map_or_else(std::collections::BTreeSet::new, |values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<std::collections::BTreeSet<_>>()
                    });
                for (name, property) in properties {
                    fields.push(format!(
                        "{}{}: {}",
                        ts_property_key(name),
                        if required.contains(name.as_str()) {
                            ""
                        } else {
                            "?"
                        },
                        ts_schema_type(property)
                    ));
                }
            }
            if schema.get("additionalProperties").and_then(Value::as_bool) != Some(false) {
                fields.push("[key: string]: unknown".to_owned());
            }
            TsTypeExpression::primary(format!("{{ {} }}", fields.join("; ")))
        }
        _ => TsTypeExpression::primary("unknown".to_owned()),
    }
}

/// Map the Rust-ish output type notation currently carried by Hydra's model
/// to a TypeScript expression without pretending that unknown domain models
/// have fields the definition never declared.
fn ts_output_type(output_type: &str) -> String {
    let output_type = output_type.trim();
    if let Some(inner) = generic_inner(output_type, "Vec") {
        return format!("Array<{}>", ts_output_type(inner));
    }
    if let Some(inner) = generic_inner(output_type, "Option") {
        return format!("{} | null", ts_output_type(inner));
    }
    if let Some(inner) = generic_inner(output_type, "Result") {
        return ts_output_type(
            split_generic_args(inner)
                .first()
                .copied()
                .unwrap_or("unknown"),
        );
    }
    match output_type {
        "()" => "void".to_owned(),
        "String" | "str" | "string" => "string".to_owned(),
        "bool" | "boolean" => "boolean".to_owned(),
        "u8" | "u16" | "u32" | "u64" | "u128" | "usize" | "i8" | "i16" | "i32" | "i64" | "i128"
        | "isize" | "f32" | "f64" | "number" => "number".to_owned(),
        "Value" | "Json" | "json" | "serde_json::Value" => "JsonValue".to_owned(),
        value
            if is_type_identifier(value)
                && !matches!(value, "ClientOptions" | "ApiError" | "JsonValue") =>
        {
            value.to_owned()
        }
        _ => "unknown".to_owned(),
    }
}

fn push_ts_named_output_types(out: &mut String, names: Vec<String>) {
    for name in names {
        push_fmt!(
            out,
            "/** Opaque domain model `{name}`; refine this alias in the consumer. */\nexport type {name} = Record<string, unknown>;\n\n"
        );
    }
}

fn ts_named_output_types(operations: &[&Operation], reserved_name: &str) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    for operation in operations {
        if operation.is_sse() {
            continue;
        }
        collect_named_output_types(operation.output_type.trim(), &mut names);
    }
    names
        .into_iter()
        .filter(|name| {
            name != reserved_name
                && !matches!(name.as_str(), "ClientOptions" | "ApiError" | "JsonValue")
        })
        .collect()
}

fn validate_ts_client_generation(
    definition: &ApiDefinition,
    config: &GenerateConfig,
) -> Result<()> {
    config.validate()?;
    let operations: Vec<&Operation> = definition
        .operations
        .iter()
        .filter(|operation| operation.generates_ts_client())
        .collect();
    let has_sse = operations.iter().any(|operation| operation.is_sse());
    let mut generated = std::collections::BTreeSet::from([
        config.ts_client_name.clone(),
        "ClientOptions".to_owned(),
        "ApiError".to_owned(),
        "JsonValue".to_owned(),
    ]);
    if has_sse {
        anyhow::ensure!(
            !matches!(config.ts_client_name.as_str(), "SseFrame" | "SseStream"),
            "ts_client_name collides with a generated TypeScript type: {}",
            config.ts_client_name
        );
        generated.insert("SseFrame".to_owned());
        generated.insert("SseStream".to_owned());
    }
    for operation in &operations {
        let method = camel_case(&operation.name);
        let reserved = if has_sse {
            matches!(
                method.as_str(),
                "constructor"
                    | "baseUrl"
                    | "token"
                    | "fetchImpl"
                    | "makeUrl"
                    | "request"
                    | "openSse"
            )
        } else {
            matches!(
                method.as_str(),
                "constructor" | "baseUrl" | "token" | "fetchImpl" | "makeUrl" | "request"
            )
        };
        anyhow::ensure!(
            !reserved,
            "operation {} generates a reserved TypeScript client member {}",
            operation.name,
            method
        );
        let prefix = pascal_case(&operation.name);
        for suffix in ["Params", "Result", "Event"] {
            let name = format!("{prefix}{suffix}");
            anyhow::ensure!(
                generated.insert(name.clone()),
                "operation {} collides with generated TypeScript identifier {}",
                operation.name,
                name
            );
        }
    }

    for name in definition.models.keys() {
        anyhow::ensure!(
            name != &config.ts_client_name,
            "model {name} collides with the configured TypeScript client class name"
        );
        anyhow::ensure!(
            !generated.contains(name),
            "model {name} collides with a generated TypeScript identifier"
        );
    }

    let mut model_names = std::collections::BTreeSet::new();
    for operation in &operations {
        if operation.is_sse() {
            continue;
        }
        collect_named_output_types(operation.output_type.trim(), &mut model_names);
    }
    for name in model_names {
        if definition.models.contains_key(&name) {
            continue;
        }
        anyhow::ensure!(
            generated.insert(name.clone()),
            "output type {name} collides with a generated TypeScript identifier"
        );
    }
    Ok(())
}

fn collect_named_output_types(output_type: &str, names: &mut std::collections::BTreeSet<String>) {
    if let Some(inner) = generic_inner(output_type, "Vec") {
        collect_named_output_types(inner.trim(), names);
        return;
    }
    if let Some(inner) = generic_inner(output_type, "Option") {
        collect_named_output_types(inner.trim(), names);
        return;
    }
    if let Some(inner) = generic_inner(output_type, "Result") {
        for argument in split_generic_args(inner) {
            collect_named_output_types(argument.trim(), names);
        }
        return;
    }
    if is_type_identifier(output_type)
        && !matches!(
            output_type,
            "String" | "str" | "string" | "bool" | "boolean" | "Value" | "Json" | "json" | "number"
        )
    {
        names.insert(output_type.to_owned());
    }
}

fn generic_inner<'a>(value: &'a str, name: &str) -> Option<&'a str> {
    let prefix = format!("{name}<");
    value
        .strip_prefix(&prefix)
        .and_then(|rest| rest.strip_suffix('>'))
}

fn split_generic_args(value: &str) -> Vec<&str> {
    let mut args = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (index, character) in value.char_indices() {
        match character {
            '<' => depth += 1,
            '>' => depth -= 1,
            ',' if depth == 0 => {
                args.push(value[start..index].trim());
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }
    args.push(value[start..].trim());
    args
}

fn is_type_identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
        && value
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_uppercase())
}

fn ts_json_literal(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::String(value) => ts_string_literal(value),
        _ => "unknown".to_owned(),
    }
}

fn ts_property_key(value: &str) -> String {
    if is_ts_property_identifier(value) {
        value.to_owned()
    } else {
        ts_string_literal(value)
    }
}

fn is_ts_property_identifier(value: &str) -> bool {
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_' || first == '$')
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '$'
        })
}

fn is_ts_identifier(value: &str) -> bool {
    is_ts_property_identifier(value)
        && !matches!(
            value,
            "any"
                | "as"
                | "boolean"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "constructor"
                | "continue"
                | "debugger"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "function"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "let"
                | "module"
                | "new"
                | "null"
                | "number"
                | "object"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "return"
                | "static"
                | "string"
                | "super"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "type"
                | "typeof"
                | "undefined"
                | "unknown"
                | "var"
                | "void"
                | "while"
                | "with"
                | "yield"
        )
}

fn ts_string_literal(value: &str) -> String {
    serde_json::to_string(value).expect("serializing a TypeScript string literal cannot fail")
}

// ── shared emission helpers ────────────────────────────────────────────────

fn generated_header(purpose: &str) -> String {
    format!("// Code generated by hydra. DO NOT EDIT.\n// {purpose}\n\n")
}

fn push_doc_comment(out: &mut String, indent: &str, text: &str) {
    for line in text.lines() {
        out.push_str(indent);
        out.push_str("/// ");
        out.push_str(line.trim());
        out.push('\n');
    }
}

fn write_if_changed(path: impl AsRef<Path>, content: &str) -> Result<()> {
    let path = path.as_ref();
    if fs::read_to_string(path).is_ok_and(|current| current == content) {
        return Ok(());
    }
    fs::write(path, content).with_context(|| format!("write {}", path.display()))
}

fn compare_file(path: impl AsRef<Path>, expected: &str) -> Result<()> {
    let path = path.as_ref();
    let actual = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    anyhow::ensure!(
        actual == expected,
        "generated artifact is stale: {} (run `hydra write`)",
        path.display()
    );
    Ok(())
}

fn rust_string_literal(value: &str) -> String {
    // `Debug` for `str` emits a Rust string literal, including Rust's
    // `\u{...}` form for control characters. JSON's `\u0001` form cannot be
    // inserted directly into generated Rust source because Rust rejects that
    // escape spelling.
    format!("{value:?}")
}

fn cli_variant_name(operation: &Operation) -> String {
    pascal_case(
        &operation
            .cli_command
            .clone()
            .unwrap_or_else(|| operation.name.clone())
            .replace('-', "_"),
    )
}

fn pascal_case(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut upper_next = true;
    for ch in value.chars() {
        if ch == '_' {
            upper_next = true;
        } else if upper_next {
            out.extend(ch.to_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn camel_case(value: &str) -> String {
    let pascal = pascal_case(value);
    let mut characters = pascal.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_lowercase().collect::<String>() + characters.as_str()
    })
}

// Keep unused-import checker satisfied for symbols referenced only from
// generated output or doc examples.
const _: Option<Surface> = None;
const _: Option<Delivery> = None;
const _: Option<&Parameter> = None;
