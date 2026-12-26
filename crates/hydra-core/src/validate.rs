//! Validation for API definitions: the guardrail layer that keeps generated
//! contracts honest.
//!
//! Every rule here exists because a generated surface once lied (see the
//! server-less spike notes in iris) — path placeholders must match declared
//! parameters, names must be collision-free, and surface allowlists must be
//! self-consistent.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde_json::Value;

use crate::{
    ApiDefinition, GENERATED_HTTP_RESERVED_NAMES, HttpErrorFieldType, HttpMethod, ModelSchema,
    Operation, ParameterLocation, ParameterType, RUST_KEYWORDS, Surface,
};

/// Validate semantic constraints that YAML parsing alone cannot enforce.
pub fn validate_definition(definition: &ApiDefinition) -> Result<()> {
    anyhow::ensure!(
        !definition.operations.is_empty(),
        "API definition must contain at least one operation"
    );

    let mut names = std::collections::BTreeSet::new();
    for operation in &definition.operations {
        anyhow::ensure!(
            is_valid_identifier(&operation.name),
            "operation name must be a Rust-safe snake_case identifier: {}",
            operation.name
        );
        anyhow::ensure!(
            names.insert(operation.name.as_str()),
            "duplicate operation name: {}",
            operation.name
        );
        anyhow::ensure!(
            !GENERATED_HTTP_RESERVED_NAMES.contains(&operation.name.as_str()),
            "operation name is reserved by generated HTTP module: {}",
            operation.name
        );
        anyhow::ensure!(
            operation.path.starts_with('/'),
            "operation {} path must start with /",
            operation.name
        );
        anyhow::ensure!(
            matches!(
                (operation.read, operation.method),
                (true, HttpMethod::Get) | (false, HttpMethod::Post)
            ),
            "operation {} read/method mismatch: reads must be GET, writes must be POST",
            operation.name
        );
        validate_operation_parameters(operation)?;
        validate_operation_surfaces(operation)?;
        validate_operation_raw_request(operation)?;
        validate_operation_raw_response(operation)?;
        validate_operation_cli_overrides(operation)?;
        validate_operation_http_error_responses(operation)?;
    }

    validate_models(definition)?;
    validate_http_error_module_names(definition)?;
    validate_ts_client_names(definition)?;

    // CLI command overrides must not collide with any generated subcommand.
    let mut cli_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for operation in &definition.operations {
        if !operation.generates_cli() {
            continue;
        }
        let name = operation
            .cli_command
            .clone()
            .unwrap_or_else(|| operation.name.clone());
        anyhow::ensure!(
            cli_names.insert(name),
            "operation {} declares a CLI command name that collides with another operation",
            operation.name
        );
    }

    Ok(())
}

/// Validate parameter names and path/parameter consistency for one operation.
fn validate_operation_parameters(operation: &Operation) -> Result<()> {
    let mut parameter_names = std::collections::BTreeSet::new();
    for parameter in &operation.parameters {
        anyhow::ensure!(
            is_valid_identifier(&parameter.name),
            "parameter name must be a Rust-safe snake_case identifier: {}.{}",
            operation.name,
            parameter.name
        );
        anyhow::ensure!(
            parameter_names.insert(parameter.name.as_str()),
            "duplicate parameter name: {}.{}",
            operation.name,
            parameter.name
        );
    }

    let path_parameters = crate::paths::path_parameters(&operation.path)?;
    for path_parameter in &path_parameters {
        anyhow::ensure!(
            operation
                .parameters
                .iter()
                .any(|parameter| parameter.name == *path_parameter
                    && parameter.location == ParameterLocation::Path),
            "operation {} path placeholder {{{}}} has no matching path parameter",
            operation.name,
            path_parameter
        );
    }
    for parameter in operation
        .parameters
        .iter()
        .filter(|parameter| parameter.location == ParameterLocation::Path)
    {
        anyhow::ensure!(
            path_parameters
                .iter()
                .any(|path_parameter| path_parameter == &parameter.name),
            "operation {} path parameter {} is not present in path {}",
            operation.name,
            parameter.name,
            operation.path
        );
    }
    Ok(())
}

/// Validate json parameters, declared schemas, and CLI representation
/// overrides for one operation. Everything is declared explicitly — this
/// layer exists so a generated surface can never guess a parameter's CLI
/// shape or MCP schema.
fn validate_operation_cli_overrides(operation: &Operation) -> Result<()> {
    // Collision namespaces across the whole operation: CLI struct field
    // names and effective long flags. Every CLI-visible parameter and
    // companion registers here — including parameters using the default
    // CLI shape — so explicit overrides cannot collide with defaults.
    let mut cli_fields: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut cli_flags: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    validate_cli_output_flags(operation, &mut cli_fields, &mut cli_flags)?;
    // Clap supplies a `help` argument and `--help` flag for every generated
    // command. Reserve both namespaces before registering the existing
    // parameter and companion shapes too; otherwise a legacy/default-shaped
    // parameter can still make generated parsing panic even though output
    // flags themselves reject the reserved names.
    cli_fields.insert("help".to_owned());
    cli_flags.insert("help".to_owned());

    for parameter in &operation.parameters {
        let label = format!("{}.{}", operation.name, parameter.name);
        validate_parameter_schema(parameter, &label)?;

        // CLI registration only matters when the CLI surface is generated.
        if !operation.generates_cli() {
            anyhow::ensure!(
                parameter.cli.is_none(),
                "parameter {label} declares a `cli` representation but operation {} \
                 does not generate the CLI surface",
                operation.name
            );
            continue;
        }

        if let Some(cli) = &parameter.cli {
            anyhow::ensure!(
                parameter.location != ParameterLocation::Path,
                "parameter {label} declares a `cli` representation but is a path \
                 parameter; path parameters are positional and keep their default \
                 CLI shape"
            );
            if let Some(flag) = &cli.flag {
                anyhow::ensure!(
                    is_kebab_case(flag),
                    "parameter {label} declares cli flag {flag:?} which is not kebab-case"
                );
            }
            anyhow::ensure!(
                !cli.multiple || parameter.ty == ParameterType::Json,
                "parameter {label} declares cli multiple: true but is not type json; \
                 repeatable flags are json-parameter-only"
            );
        } else {
            // No CLI override: a json parameter would fall back to an
            // inferred CLI shape (a single Value flag), which is forbidden.
            anyhow::ensure!(
                parameter.ty != ParameterType::Json,
                "parameter {label} is type json on a CLI-generating operation \
                 but declares no `cli` representation; the CLI shape must be \
                 declared explicitly (flag/multiple/companions)"
            );
        }

        // Register the parameter's CLI field name and, for non-positional
        // parameters, its actual generated long flag. Most default fields use
        // clap's kebab-case derivation, but a `multiple` override emits an
        // explicit `long = ...` attribute whose omitted flag preserves the
        // parameter spelling. Validation must reserve what codegen emits, not
        // a normalized approximation of it.
        anyhow::ensure!(
            cli_fields.insert(parameter.name.clone()),
            "operation {} declares colliding CLI fields: {}",
            operation.name,
            parameter.name
        );
        if parameter.location != ParameterLocation::Path {
            let effective_flag = effective_cli_long_flag(parameter);
            anyhow::ensure!(
                cli_flags.insert(effective_flag.clone()),
                "operation {} declares colliding CLI flags: {effective_flag}",
                operation.name
            );
        }

        if let Some(cli) = &parameter.cli {
            for companion in &cli.companions {
                anyhow::ensure!(
                    is_kebab_case(&companion.flag),
                    "parameter {label} companion declares flag {:?} which is not kebab-case",
                    companion.flag
                );
                anyhow::ensure!(
                    crate::validate::is_valid_identifier(&companion.field),
                    "parameter {label} companion declares field {:?} which is not a \
                     Rust-safe snake_case identifier",
                    companion.field
                );
                anyhow::ensure!(
                    cli_flags.insert(companion.flag.clone()),
                    "operation {} declares colliding CLI flags: {}",
                    operation.name,
                    companion.flag
                );
                anyhow::ensure!(
                    cli_fields.insert(companion.field.clone()),
                    "operation {} declares colliding CLI fields: {} (companion field)",
                    operation.name,
                    companion.field
                );
            }
        }
    }

    Ok(())
}

/// Validate typed HTTP-error declarations before code generation.
///
/// Error response semantics are deliberately closed in v1: declarations
/// choose a status and a flat string body shape, while the consuming runtime
/// decides when to return one. Validation rejects ambiguity before an emitted
/// public constructor can compile into a misleading wire contract.
fn validate_operation_http_error_responses(operation: &Operation) -> Result<()> {
    if operation.http_error_responses.is_empty() {
        return Ok(());
    }

    anyhow::ensure!(
        operation.generates_http(),
        "operation {} declares http_error_responses but does not generate the HTTP surface",
        operation.name
    );

    let mut response_names = std::collections::BTreeSet::new();
    let mut response_type_names = std::collections::BTreeSet::new();
    for response in &operation.http_error_responses {
        anyhow::ensure!(
            is_valid_identifier(&response.name),
            "operation {} declares HTTP error response {:?} which is not a Rust-safe snake_case identifier",
            operation.name,
            response.name
        );
        anyhow::ensure!(
            response_names.insert(response.name.as_str()),
            "operation {} declares duplicate HTTP error response name: {}",
            operation.name,
            response.name
        );
        // Generated body/response type names use PascalCase. Distinct valid
        // snake-case names such as `a_b` and `a__b` can otherwise collapse to
        // one Rust item, so reserve the exact emitted identifier too.
        let response_type_name = pascal_case(&response.name);
        anyhow::ensure!(
            response_type_names.insert(response_type_name.clone()),
            "operation {} declares HTTP error responses that collide after generated type casing: {}",
            operation.name,
            response_type_name
        );
        anyhow::ensure!(
            (400..=599).contains(&response.status),
            "operation {} HTTP error response {} declares status {}; expected 400 through 599",
            operation.name,
            response.name,
            response.status
        );

        let mut field_names = std::collections::BTreeSet::new();
        for field in &response.fields {
            anyhow::ensure!(
                is_valid_identifier(&field.name),
                "operation {} HTTP error response {} declares field {:?} which is not a Rust-safe snake_case identifier",
                operation.name,
                response.name,
                field.name
            );
            anyhow::ensure!(
                field_names.insert(field.name.as_str()),
                "operation {} HTTP error response {} declares duplicate field name: {}",
                operation.name,
                response.name,
                field.name
            );
            anyhow::ensure!(
                matches!(field.ty, HttpErrorFieldType::String),
                "operation {} HTTP error response {} field {} uses an unsupported type",
                operation.name,
                response.name,
                field.name
            );
            anyhow::ensure!(
                field.constant.is_none() || field.required,
                "operation {} HTTP error response {} field {} declares const but is optional; constants require required: true",
                operation.name,
                response.name,
                field.name
            );
        }
    }

    Ok(())
}

/// Reject collisions between generated HTTP-error module names and existing
/// generated HTTP items before Rust reports an opaque duplicate-item error.
fn validate_http_error_module_names(definition: &ApiDefinition) -> Result<()> {
    let mut generated_item_names = std::collections::BTreeSet::new();
    for operation in definition
        .operations
        .iter()
        .filter(|op| op.generates_http())
    {
        let item_name = if operation.is_sse() {
            format!("bind_{}", operation.name)
        } else {
            operation.name.clone()
        };
        generated_item_names.insert(item_name);
    }

    for operation in definition
        .operations
        .iter()
        .filter(|op| !op.http_error_responses.is_empty())
    {
        let module_name = format!("{}_http_errors", operation.name);
        anyhow::ensure!(
            generated_item_names.insert(module_name.clone()),
            "operation {} HTTP error module {} collides with an existing generated HTTP item",
            operation.name,
            module_name
        );
    }

    Ok(())
}

/// Return the exact long-option spelling emitted for a non-positional
/// parameter.
///
/// Scalar/default fields use clap's normal `snake_case` to `kebab-case`
/// derivation. Repeatable JSON overrides deliberately emit an explicit long
/// attribute so a missing `cli.flag` preserves the declared parameter spelling;
/// this distinction keeps validation's collision namespace identical to the
/// generated CLI.
fn effective_cli_long_flag(parameter: &crate::Parameter) -> String {
    match parameter.cli.as_ref() {
        Some(cli) if cli.multiple => cli.effective_flag(&parameter.name),
        Some(cli) => cli
            .flag
            .clone()
            .unwrap_or_else(|| parameter.name.replace('_', "-")),
        None => parameter.name.replace('_', "-"),
    }
}

/// Validate and register operation-level presentation flags before
/// parameter/companion registration claims the remaining CLI namespace.
fn validate_cli_output_flags(
    operation: &Operation,
    cli_fields: &mut std::collections::BTreeSet<String>,
    cli_flags: &mut std::collections::BTreeSet<String>,
) -> Result<()> {
    if !operation.generates_cli() {
        anyhow::ensure!(
            operation.cli_output_flags.is_empty(),
            "operation {} declares cli_output_flags but does not generate the CLI surface",
            operation.name
        );
        return Ok(());
    }

    // Output flags are presentation-only booleans. Subsequent parameter and
    // companion registration checks these claims against default-shaped and
    // positional fields, while the flags never enter request projection.
    for output_flag in &operation.cli_output_flags {
        anyhow::ensure!(
            is_kebab_case(&output_flag.flag),
            "operation {} declares cli output flag {:?} which is not kebab-case",
            operation.name,
            output_flag.flag
        );
        anyhow::ensure!(
            is_valid_identifier(&output_flag.field),
            "operation {} declares cli output field {:?} which is not a Rust-safe snake_case identifier",
            operation.name,
            output_flag.field
        );
        anyhow::ensure!(
            output_flag.flag != "help",
            "operation {} declares cli output flag help, which collides with clap's reserved --help flag",
            operation.name
        );
        anyhow::ensure!(
            output_flag.field != "help",
            "operation {} declares cli output field help, which collides with clap's reserved help argument",
            operation.name
        );
        anyhow::ensure!(
            cli_flags.insert(output_flag.flag.clone()),
            "operation {} declares colliding CLI flags: {}",
            operation.name,
            output_flag.flag
        );
        anyhow::ensure!(
            cli_fields.insert(output_flag.field.clone()),
            "operation {} declares colliding CLI fields: {} (output flag field)",
            operation.name,
            output_flag.field
        );
    }
    Ok(())
}

/// Validate the json/schema pairing for one parameter: json parameters
/// are body-only and must declare an object schema; schemas are
/// json-parameter-only.
fn validate_parameter_schema(parameter: &crate::Parameter, label: &str) -> Result<()> {
    if parameter.ty == ParameterType::Json {
        anyhow::ensure!(
            parameter.location == ParameterLocation::Body,
            "parameter {label} is type json but not located in the body; \
             json parameters are body-only"
        );
        anyhow::ensure!(
            parameter
                .schema
                .as_ref()
                .is_some_and(serde_json::Value::is_object),
            "parameter {label} is type json but declares no object `schema`; \
             json parameters must declare their JSON Schema explicitly"
        );
    }
    anyhow::ensure!(
        parameter.ty == ParameterType::Json || parameter.schema.is_none(),
        "parameter {label} declares a `schema` but is not type json; \
         schemas are json-parameter-only"
    );
    Ok(())
}

/// Validate the raw-request escape hatch: it is an HTTP-surface-only
/// feature, so raw operations must not appear on CLI or MCP, must not
/// stream, and must not declare body-location parameters (the raw bytes
/// replace JSON body extraction).
fn validate_operation_raw_request(operation: &Operation) -> Result<()> {
    if !operation.is_raw_request() {
        return Ok(());
    }
    // `surfaces: None` means "all surfaces"; raw request access is an
    // HTTP-only escape hatch, so the allowlist must be exactly [http].
    anyhow::ensure!(
        operation
            .surfaces
            .as_ref()
            .is_some_and(|surfaces| surfaces.len() == 1 && surfaces.contains(&Surface::Http)),
        "operation {} uses raw_request but does not list exactly the http surface; \
         raw request access is http-only",
        operation.name
    );
    anyhow::ensure!(
        !operation.is_sse(),
        "operation {} uses raw_request with delivery: sse; \
         raw request access is unary-only",
        operation.name
    );
    anyhow::ensure!(
        operation
            .parameters
            .iter()
            .all(|parameter| parameter.location != ParameterLocation::Body),
        "operation {} uses raw_request but declares a body-location parameter; \
         the raw body bytes replace JSON body extraction",
        operation.name
    );
    Ok(())
}

/// Validate the finite raw-response contract without changing the existing
/// raw-request input boundary.
fn validate_operation_raw_response(operation: &Operation) -> Result<()> {
    if !operation.is_raw_response() {
        anyhow::ensure!(
            operation.raw_response_content_type.is_none(),
            "operation {} declares raw_response_content_type without raw_response: true",
            operation.name
        );
        return Ok(());
    }

    anyhow::ensure!(
        operation
            .surfaces
            .as_ref()
            .is_some_and(|surfaces| surfaces.len() == 1 && surfaces.contains(&Surface::Http)),
        "operation {} uses raw_response but does not list exactly the http surface; \
         raw responses are http-only",
        operation.name
    );
    anyhow::ensure!(
        !operation.is_sse(),
        "operation {} uses raw_response with delivery: sse; raw responses are unary-only",
        operation.name
    );
    anyhow::ensure!(
        !operation.is_raw_request(),
        "operation {} uses both raw_request and raw_response; this combination is unsupported",
        operation.name
    );
    anyhow::ensure!(
        operation.http_error_responses.is_empty(),
        "operation {} uses raw_response with http_error_responses; typed HTTP errors are unsupported",
        operation.name
    );
    anyhow::ensure!(
        operation.cli_command.is_none()
            && operation.cli_output_flags.is_empty()
            && operation
                .parameters
                .iter()
                .all(|parameter| parameter.cli.is_none()),
        "operation {} uses raw_response with CLI-specific options; CLI options are unsupported",
        operation.name
    );

    let Some(content_type) = operation.raw_response_content_type.as_deref() else {
        anyhow::bail!(
            "operation {} uses raw_response but declares no raw_response_content_type",
            operation.name
        );
    };
    anyhow::ensure!(
        is_valid_raw_response_content_type(content_type),
        "operation {} declares invalid raw_response_content_type {content_type:?}; \
         expected an explicit ASCII MIME type/subtype token without parameters or wildcards",
        operation.name
    );
    Ok(())
}

/// Accept one literal MIME type/subtype using HTTP token characters only.
/// Wildcards are deliberately excluded even though `*` is an HTTP token.
fn is_valid_raw_response_content_type(value: &str) -> bool {
    let Some((media_type, subtype)) = value.split_once('/') else {
        return false;
    };
    if media_type.is_empty() || subtype.is_empty() || subtype.contains('/') || !value.is_ascii() {
        return false;
    }
    let is_token = |part: &str| {
        part.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'+-.^_`|~".contains(&byte))
    };
    is_token(media_type) && is_token(subtype)
}

/// Validate surface allowlists, delivery-kind rules, and CLI command names.
fn validate_operation_surfaces(operation: &Operation) -> Result<()> {
    if let Some(surfaces) = &operation.surfaces {
        anyhow::ensure!(
            !surfaces.is_empty(),
            "operation {} declares an empty surfaces list",
            operation.name
        );
        let mut unique = std::collections::BTreeSet::new();
        for surface in surfaces.iter().map(|s| format!("{s:?}")) {
            anyhow::ensure!(
                unique.insert(surface),
                "operation {} lists a surface more than once",
                operation.name
            );
        }
    }
    if operation.is_sse() {
        anyhow::ensure!(
            operation.generates_http(),
            "operation {} uses delivery: sse but does not list the http surface",
            operation.name
        );
        anyhow::ensure!(
            operation.method == HttpMethod::Get,
            "operation {} uses delivery: sse but is not a GET",
            operation.name
        );
        anyhow::ensure!(
            !operation.generates_mcp(),
            "operation {} uses delivery: sse but lists the mcp surface; \
             SSE operations are excluded from MCP generation",
            operation.name
        );
        anyhow::ensure!(
            operation
                .parameters
                .iter()
                .all(|parameter| parameter.location != ParameterLocation::Body),
            "operation {} uses delivery: sse with a body parameter; \
             SSE requests are GET without a request body",
            operation.name
        );
    }
    if let Some(cli_command) = &operation.cli_command {
        anyhow::ensure!(
            !cli_command.is_empty(),
            "operation {} declares an empty cli_command",
            operation.name
        );
        anyhow::ensure!(
            is_kebab_case(cli_command),
            "operation {} declares cli_command {cli_command:?} which is not kebab-case",
            operation.name
        );
    }
    Ok(())
}

/// Keywords accepted by the declared response-model subset.
const MODEL_SCHEMA_KEYWORDS: &[&str] = &[
    "$ref",
    "additionalProperties",
    "description",
    "enum",
    "format",
    "items",
    "maximum",
    "minimum",
    "properties",
    "required",
    "type",
];

/// JSON Schema type names accepted by the declared response-model subset.
const MODEL_SCHEMA_TYPES: &[&str] = &[
    "array", "boolean", "integer", "null", "number", "object", "string",
];

/// `format` annotations accepted by the declared response-model subset.
const MODEL_SCHEMA_FORMATS: &[&str] = &["uuid", "date-time", "uri"];

/// Validate declared response models and every operation's `output_schema`.
///
/// Model declarations are fail-closed: only the documented subset is
/// accepted, every `$ref` must resolve inside `#/models/<Name>`, objects are
/// closed unless explicitly opened, and model names cannot collide with a
/// generated TypeScript identifier. Diagnostics always name the model and the
/// JSON path of the offending schema node.
fn validate_models(definition: &ApiDefinition) -> Result<()> {
    for (name, schema) in &definition.models {
        anyhow::ensure!(
            is_model_name(name),
            "model name must be a PascalCase identifier matching [A-Z][A-Za-z0-9_]*: {name}"
        );
        anyhow::ensure!(
            schema.is_object(),
            "model {name} must be a JSON object schema"
        );
        validate_model_schema_node(name, schema, "", &definition.models)?;
    }

    for operation in &definition.operations {
        let Some(model_name) = &operation.output_schema else {
            continue;
        };
        anyhow::ensure!(
            is_model_name(model_name),
            "operation {} output_schema must name a model with a PascalCase identifier: {model_name}",
            operation.name
        );
        anyhow::ensure!(
            definition.models.contains_key(model_name),
            "operation {} output_schema names undeclared model: {model_name}",
            operation.name
        );
        anyhow::ensure!(
            !operation.is_raw_request(),
            "operation {} declares output_schema but uses raw_request; raw operations have no JSON response schema",
            operation.name
        );
        anyhow::ensure!(
            !operation.is_raw_response(),
            "operation {} declares output_schema but uses raw_response; raw byte responses have no JSON schema",
            operation.name
        );
    }

    validate_model_generated_identifier_collisions(definition)
}

/// Validate one schema node, carrying the model name and JSON path.
fn validate_model_schema_node(
    model_name: &str,
    schema: &Value,
    path: &str,
    models: &BTreeMap<String, ModelSchema>,
) -> Result<()> {
    let Some(object) = schema.as_object() else {
        anyhow::bail!(
            "model {model_name} schema at {} must be a JSON object",
            display_schema_path(path)
        );
    };
    if object.is_empty() {
        return Ok(());
    }

    for keyword in object.keys() {
        anyhow::ensure!(
            MODEL_SCHEMA_KEYWORDS.contains(&keyword.as_str()),
            "model {model_name} uses unsupported keyword `{keyword}` at {}",
            display_schema_path(path)
        );
    }

    if let Some(reference) = object.get("$ref") {
        validate_model_ref(model_name, reference, path, models)?;
        anyhow::ensure!(
            object.len() == 1 || (object.len() == 2 && object.contains_key("description")),
            "model {model_name} $ref at {} may only be accompanied by `description`",
            display_schema_path(path)
        );
        if let Some(description) = object.get("description") {
            anyhow::ensure!(
                description.is_string(),
                "model {model_name} description at {} must be a string",
                display_schema_path(path)
            );
        }
        return Ok(());
    }

    let types = model_schema_types(model_name, object, path)?;
    validate_model_object_keywords(model_name, object, types.as_ref(), path, models)?;
    validate_model_value_keywords(model_name, object, types.as_ref(), path, models)
}

/// Validate object-structure keywords and their required declared type.
fn validate_model_object_keywords(
    model_name: &str,
    object: &serde_json::Map<String, Value>,
    types: Option<&BTreeSet<String>>,
    path: &str,
    models: &BTreeMap<String, ModelSchema>,
) -> Result<()> {
    if object.contains_key("properties")
        || object.contains_key("required")
        || object.contains_key("additionalProperties")
    {
        require_schema_type(model_name, types, path, "object", "an object schema")?;
    }
    if let Some(properties) = object.get("properties") {
        let Some(properties) = properties.as_object() else {
            anyhow::bail!(
                "model {model_name} properties at {} must be an object",
                display_schema_path(path)
            );
        };
        for (property_name, property_schema) in properties {
            anyhow::ensure!(
                !property_name.is_empty(),
                "model {model_name} declares an empty property name at {}",
                display_schema_path(path)
            );
            let property_path =
                format!("{path}/properties/{}", escape_pointer_token(property_name));
            validate_model_schema_node(model_name, property_schema, &property_path, models)?;
        }
    }
    if let Some(required) = object.get("required") {
        let Some(required) = required.as_array() else {
            anyhow::bail!(
                "model {model_name} required at {} must be an array of property names",
                display_schema_path(path)
            );
        };
        let properties = object.get("properties").and_then(Value::as_object);
        let mut seen = BTreeSet::new();
        for entry in required {
            let Some(required_name) = entry.as_str() else {
                anyhow::bail!(
                    "model {model_name} required at {} must contain only strings",
                    display_schema_path(path)
                );
            };
            anyhow::ensure!(
                seen.insert(required_name),
                "model {model_name} lists duplicate required property {required_name} at {}",
                display_schema_path(path)
            );
            anyhow::ensure!(
                properties.is_some_and(|properties| properties.contains_key(required_name)),
                "model {model_name} requires undeclared property {required_name} at {}",
                display_schema_path(path)
            );
        }
    }
    if let Some(additional) = object.get("additionalProperties") {
        anyhow::ensure!(
            additional.is_boolean(),
            "model {model_name} additionalProperties at {} must be a boolean",
            display_schema_path(path)
        );
    }
    Ok(())
}

/// Validate value-structure keywords and their required declared types.
fn validate_model_value_keywords(
    model_name: &str,
    object: &serde_json::Map<String, Value>,
    types: Option<&BTreeSet<String>>,
    path: &str,
    models: &BTreeMap<String, ModelSchema>,
) -> Result<()> {
    if let Some(items) = object.get("items") {
        require_schema_type(model_name, types, path, "array", "an array schema")?;
        anyhow::ensure!(
            items.is_object(),
            "model {model_name} items at {} must be an object schema; tuple items are unsupported",
            display_schema_path(path)
        );
        validate_model_schema_node(model_name, items, &format!("{path}/items"), models)?;
    }
    if types.is_some_and(|types| types.contains("array")) {
        anyhow::ensure!(
            object.contains_key("items"),
            "model {model_name} array schema at {} must declare items",
            display_schema_path(path)
        );
    }
    if let Some(format) = object.get("format") {
        require_schema_type(model_name, types, path, "string", "a string schema")?;
        let Some(format) = format.as_str() else {
            anyhow::bail!(
                "model {model_name} format at {} must be a string",
                display_schema_path(path)
            );
        };
        anyhow::ensure!(
            MODEL_SCHEMA_FORMATS.contains(&format),
            "model {model_name} format at {} must be one of uuid, date-time, uri: {format}",
            display_schema_path(path)
        );
    }
    if let Some(description) = object.get("description") {
        anyhow::ensure!(
            description.is_string(),
            "model {model_name} description at {} must be a string",
            display_schema_path(path)
        );
    }
    if let Some(enum_values) = object.get("enum") {
        validate_model_enum(model_name, enum_values, types, path)?;
    }
    for bound in ["minimum", "maximum"] {
        if let Some(value) = object.get(bound) {
            anyhow::ensure!(
                value.is_number(),
                "model {model_name} {bound} at {} must be a number",
                display_schema_path(path)
            );
            require_numeric_schema_type(model_name, types, path, bound)?;
        }
    }
    if let (Some(minimum), Some(maximum)) = (
        object.get("minimum").and_then(Value::as_f64),
        object.get("maximum").and_then(Value::as_f64),
    ) {
        anyhow::ensure!(
            minimum <= maximum,
            "model {model_name} minimum at {} must not exceed maximum",
            display_schema_path(path)
        );
    }
    Ok(())
}

/// Validate the `type` keyword, returning the declared set when present.
fn model_schema_types(
    model_name: &str,
    object: &serde_json::Map<String, Value>,
    path: &str,
) -> Result<Option<BTreeSet<String>>> {
    match object.get("type") {
        None => Ok(None),
        Some(Value::String(kind)) => {
            validate_schema_type_name(model_name, kind, path)?;
            Ok(Some(BTreeSet::from([kind.clone()])))
        }
        Some(Value::Array(kinds)) => {
            anyhow::ensure!(
                !kinds.is_empty(),
                "model {model_name} type array at {} must not be empty",
                display_schema_path(path)
            );
            let mut types = BTreeSet::new();
            for kind in kinds {
                let Some(kind) = kind.as_str() else {
                    anyhow::bail!(
                        "model {model_name} type array at {} must contain only strings",
                        display_schema_path(path)
                    );
                };
                validate_schema_type_name(model_name, kind, path)?;
                anyhow::ensure!(
                    types.insert(kind.to_owned()),
                    "model {model_name} type array at {} lists duplicate type {kind}",
                    display_schema_path(path)
                );
            }
            Ok(Some(types))
        }
        Some(_) => anyhow::bail!(
            "model {model_name} type at {} must be a string or an array of strings",
            display_schema_path(path)
        ),
    }
}

fn validate_schema_type_name(model_name: &str, kind: &str, path: &str) -> Result<()> {
    anyhow::ensure!(
        MODEL_SCHEMA_TYPES.contains(&kind),
        "model {model_name} uses unsupported JSON Schema type `{kind}` at {}",
        display_schema_path(path)
    );
    Ok(())
}

/// Require the schema's declared types to include `required_type`.
fn require_schema_type(
    model_name: &str,
    types: Option<&BTreeSet<String>>,
    path: &str,
    required_type: &str,
    description: &str,
) -> Result<()> {
    anyhow::ensure!(
        types.is_some_and(|types| types.contains(required_type)),
        "model {model_name} keyword at {} requires {description} with type: {required_type}",
        display_schema_path(path)
    );
    Ok(())
}

fn require_numeric_schema_type(
    model_name: &str,
    types: Option<&BTreeSet<String>>,
    path: &str,
    bound: &str,
) -> Result<()> {
    anyhow::ensure!(
        types.is_some_and(|types| types.contains("integer") || types.contains("number")),
        "model {model_name} {bound} at {} requires type: integer or number",
        display_schema_path(path)
    );
    Ok(())
}

/// Validate an `enum` declaration: non-empty scalars consistent with `type`.
fn validate_model_enum(
    model_name: &str,
    enum_values: &Value,
    types: Option<&BTreeSet<String>>,
    path: &str,
) -> Result<()> {
    let Some(enum_values) = enum_values.as_array() else {
        anyhow::bail!(
            "model {model_name} enum at {} must be a non-empty array",
            display_schema_path(path)
        );
    };
    anyhow::ensure!(
        !enum_values.is_empty(),
        "model {model_name} enum at {} must be a non-empty array",
        display_schema_path(path)
    );
    let types = types.ok_or_else(|| {
        anyhow::anyhow!(
            "model {model_name} enum at {} requires an explicit type",
            display_schema_path(path)
        )
    })?;
    anyhow::ensure!(
        types.iter().all(|kind| matches!(
            kind.as_str(),
            "string" | "integer" | "number" | "boolean" | "null"
        )),
        "model {model_name} enum at {} is only supported for scalar types",
        display_schema_path(path)
    );
    for value in enum_values {
        anyhow::ensure!(
            matches!(
                value,
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)
            ),
            "model {model_name} enum at {} must contain only JSON scalars",
            display_schema_path(path)
        );
        anyhow::ensure!(
            enum_value_matches(value, types),
            "model {model_name} enum value {value} at {} is inconsistent with its declared type",
            display_schema_path(path)
        );
    }
    Ok(())
}

fn enum_value_matches(value: &Value, types: &BTreeSet<String>) -> bool {
    types.iter().any(|kind| match (kind.as_str(), value) {
        ("string", Value::String(_))
        | ("boolean", Value::Bool(_))
        | ("null", Value::Null)
        | ("number", Value::Number(_)) => true,
        ("integer", Value::Number(number)) => {
            number.as_f64().is_some_and(|number| number.fract() == 0.0)
        }
        _ => false,
    })
}

fn validate_model_ref(
    model_name: &str,
    reference: &Value,
    path: &str,
    models: &BTreeMap<String, ModelSchema>,
) -> Result<()> {
    let Some(reference) = reference.as_str() else {
        anyhow::bail!(
            "model {model_name} $ref at {} must be a string",
            display_schema_path(path)
        );
    };
    let target = reference.strip_prefix("#/models/").unwrap_or_default();
    anyhow::ensure!(
        !target.is_empty() && !target.contains('/'),
        "model {model_name} $ref at {} must be exactly #/models/<Name>: {reference}",
        display_schema_path(path)
    );
    anyhow::ensure!(
        is_model_name(target),
        "model {model_name} $ref at {} names an invalid model identifier: {target}",
        display_schema_path(path)
    );
    anyhow::ensure!(
        models.contains_key(target),
        "model {model_name} $ref at {} names undeclared model: {target}",
        display_schema_path(path)
    );
    Ok(())
}

/// Reject model names that would collide with generated TypeScript identifiers.
fn validate_model_generated_identifier_collisions(definition: &ApiDefinition) -> Result<()> {
    if definition.models.is_empty() {
        return Ok(());
    }
    let ts_operations: Vec<&Operation> = definition
        .operations
        .iter()
        .filter(|operation| operation.generates_ts_client())
        .collect();
    let has_sse = ts_operations.iter().any(|operation| operation.is_sse());
    let mut generated = BTreeSet::from([
        "ApiError".to_owned(),
        "ClientOptions".to_owned(),
        "JsonValue".to_owned(),
    ]);
    if has_sse {
        generated.insert("SseFrame".to_owned());
        generated.insert("SseStream".to_owned());
    }
    for operation in &ts_operations {
        let prefix = typescript_pascal_case(&operation.name);
        for suffix in ["Params", "Result", "Event"] {
            generated.insert(format!("{prefix}{suffix}"));
        }
    }
    for name in definition.models.keys() {
        anyhow::ensure!(
            !generated.contains(name),
            "model {name} collides with generated TypeScript identifier {name}"
        );
    }
    Ok(())
}

fn is_model_name(value: &str) -> bool {
    let mut characters = value.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_uppercase())
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

fn escape_pointer_token(value: &str) -> String {
    value.replace('~', "~0").replace('/', "~1")
}

const fn display_schema_path(path: &str) -> &str {
    if path.is_empty() { "/" } else { path }
}

/// Reject collisions in the TypeScript identifiers emitted for operations.
///
/// Snake-case identifiers such as `foo_bar` and `foo__bar` are distinct in the
/// source model but collapse to the same TypeScript method/type spelling.
/// Reserve the client's private helper names too, and the streaming runtime's
/// exported names when an SSE operation opts into the client surface, so a
/// generated operation cannot make the emitted class uncompilable.
fn validate_ts_client_names(definition: &ApiDefinition) -> Result<()> {
    let ts_operations: Vec<&Operation> = definition
        .operations
        .iter()
        .filter(|operation| operation.generates_ts_client())
        .collect();
    let has_sse = ts_operations.iter().any(|operation| operation.is_sse());
    let mut methods = std::collections::BTreeSet::new();
    let mut types = std::collections::BTreeSet::from([
        "ClientOptions".to_owned(),
        "ApiError".to_owned(),
        "JsonValue".to_owned(),
    ]);
    if has_sse {
        types.insert("SseFrame".to_owned());
        types.insert("SseStream".to_owned());
    }
    for operation in &ts_operations {
        let method = typescript_camel_case(&operation.name);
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
            "operation {} generates reserved TypeScript client method {}",
            operation.name,
            method
        );
        anyhow::ensure!(
            methods.insert(method.clone()),
            "operations generate colliding TypeScript client methods: {method}"
        );

        let prefix = typescript_pascal_case(&operation.name);
        let mut suffixes = vec!["Params"];
        if !operation.is_sse() {
            suffixes.push("Result");
        }
        for suffix in suffixes {
            let name = format!("{prefix}{suffix}");
            anyhow::ensure!(
                types.insert(name.clone()),
                "operations generate colliding TypeScript client types: {name}"
            );
        }
    }

    let mut output_types = std::collections::BTreeSet::new();
    for operation in ts_operations.iter().filter(|operation| !operation.is_sse()) {
        collect_typescript_output_names(operation.output_type.trim(), &mut output_types);
    }
    for name in output_types {
        // A declared model occupies its own name in the emitted type
        // namespace; the output label resolves to that declaration rather
        // than generating an opaque alias.
        if definition.models.contains_key(&name) {
            continue;
        }
        anyhow::ensure!(
            types.insert(name.clone()),
            "output type {name} collides with a generated TypeScript identifier"
        );
    }
    Ok(())
}

fn typescript_pascal_case(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut upper_next = true;
    for character in value.chars() {
        if character == '_' {
            upper_next = true;
        } else if upper_next {
            out.extend(character.to_uppercase());
            upper_next = false;
        } else {
            out.push(character);
        }
    }
    out
}

fn typescript_camel_case(value: &str) -> String {
    let pascal = typescript_pascal_case(value);
    let mut characters = pascal.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_lowercase().collect::<String>() + characters.as_str()
    })
}

fn collect_typescript_output_names(
    output_type: &str,
    names: &mut std::collections::BTreeSet<String>,
) {
    for wrapper in ["Vec", "Option", "Result"] {
        if let Some(inner) = output_type
            .strip_prefix(&format!("{wrapper}<"))
            .and_then(|rest| rest.strip_suffix('>'))
        {
            if wrapper == "Result" {
                for argument in inner.split(',') {
                    collect_typescript_output_names(argument.trim(), names);
                }
            } else {
                collect_typescript_output_names(inner.trim(), names);
            }
            return;
        }
    }
    if is_typescript_output_identifier(output_type)
        && !matches!(
            output_type,
            "String" | "str" | "string" | "bool" | "boolean" | "Value" | "Json" | "json" | "number"
        )
    {
        names.insert(output_type.to_owned());
    }
}

fn is_typescript_output_identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
        && value
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_uppercase())
}

/// Whether a value is lowercase kebab-case (letters, digits, single hyphens).
fn is_kebab_case(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value.ends_with('-')
        && !value.contains("--")
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub(crate) fn is_valid_identifier(value: &str) -> bool {
    is_snake_case(value) && !value.as_bytes()[0].is_ascii_digit() && !RUST_KEYWORDS.contains(&value)
}

fn is_snake_case(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !value.starts_with('_')
        && !value.ends_with('_')
}

/// Mirror the code generator's identifier casing for collision validation.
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
