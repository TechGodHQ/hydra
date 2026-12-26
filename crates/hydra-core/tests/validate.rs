//! Integration coverage for the semantic validation rules in
//! [`hydra_core::validate::validate_definition`].
//!
//! Each rule-specific test asserts the exact diagnostic produced by that rule
//! (not merely that validation failed) and pairs it with one passing case, so
//! the rule's boundary is explicit rather than inferred from a neighbouring
//! rule firing first.

use hydra_core::{
    ApiDefinition, Delivery, HttpMethod, Operation, Parameter, ParameterLocation, ParameterType,
};

/// Minimal otherwise-valid read operation used as the base of each case.
fn read_operation(name: &str) -> Operation {
    Operation {
        name: name.into(),
        description: "Read items.".into(),
        method: HttpMethod::Get,
        path: "/items".into(),
        read: true,
        output_type: "Vec<Item>".into(),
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
    }
}

/// Definition wrapping the operations under test.
const fn definition(operations: Vec<Operation>) -> ApiDefinition {
    ApiDefinition {
        models: std::collections::BTreeMap::new(),
        operations,
    }
}

/// Otherwise-valid query parameter used to isolate parameter-rule failures.
fn query_parameter(name: &str) -> Parameter {
    Parameter {
        name: name.into(),
        description: "A query parameter.".into(),
        ty: ParameterType::String,
        required: false,
        location: ParameterLocation::Query,
        schema: None,
        cli: None,
    }
}

#[test]
fn rejects_empty_definition_and_accepts_one_valid_operation() {
    let error = hydra_core::validate::validate_definition(&definition(vec![]))
        .expect_err("a definition with no operations must be rejected");
    assert!(
        error
            .to_string()
            .contains("API definition must contain at least one operation"),
        "unexpected diagnostic: {error}"
    );

    let valid = definition(vec![read_operation("list_items")]);
    hydra_core::validate::validate_definition(&valid)
        .expect("one valid operation must pass validation");
}

#[test]
fn rejects_invalid_operation_name_and_accepts_snake_case() {
    let invalid = definition(vec![read_operation("Not-Snake")]);
    let error = hydra_core::validate::validate_definition(&invalid)
        .expect_err("a non-snake-case operation name must be rejected");
    assert!(
        error
            .to_string()
            .contains("operation name must be a Rust-safe snake_case identifier: Not-Snake"),
        "unexpected diagnostic: {error}"
    );

    let valid = definition(vec![read_operation("read_items")]);
    hydra_core::validate::validate_definition(&valid)
        .expect("a snake_case operation name must pass validation");
}

#[test]
fn rejects_invalid_parameter_identifier_and_accepts_snake_case() {
    let mut operation = read_operation("read_item");
    operation.parameters = vec![query_parameter("Bad-Name")];
    let error = hydra_core::validate::validate_definition(&definition(vec![operation]))
        .expect_err("a non-snake-case parameter name must be rejected");
    assert!(
        error.to_string().contains(
            "parameter name must be a Rust-safe snake_case identifier: read_item.Bad-Name"
        ),
        "unexpected diagnostic: {error}"
    );

    let mut operation = read_operation("read_item");
    operation.parameters = vec![query_parameter("item_id")];
    hydra_core::validate::validate_definition(&definition(vec![operation]))
        .expect("a snake_case parameter name must pass validation");
}

#[test]
fn rejects_duplicate_parameter_name_and_accepts_distinct_names() {
    let mut operation = read_operation("read_item");
    operation.parameters = vec![query_parameter("item_id"), query_parameter("item_id")];
    let error = hydra_core::validate::validate_definition(&definition(vec![operation]))
        .expect_err("two parameters sharing a name must be rejected");
    assert!(
        error
            .to_string()
            .contains("duplicate parameter name: read_item.item_id"),
        "unexpected diagnostic: {error}"
    );

    let mut operation = read_operation("read_item");
    operation.parameters = vec![query_parameter("item_id"), query_parameter("limit")];
    hydra_core::validate::validate_definition(&definition(vec![operation]))
        .expect("distinct parameter names must pass validation");
}

#[test]
fn rejects_duplicate_operation_name_and_accepts_distinct_names() {
    let error = hydra_core::validate::validate_definition(&definition(vec![
        read_operation("list_items"),
        read_operation("list_items"),
    ]))
    .expect_err("two operations sharing a name must be rejected");
    assert!(
        error
            .to_string()
            .contains("duplicate operation name: list_items"),
        "unexpected diagnostic: {error}"
    );

    let valid = definition(vec![
        read_operation("list_items"),
        read_operation("get_item"),
    ]);
    hydra_core::validate::validate_definition(&valid)
        .expect("distinct operation names must pass validation");
}

fn definition_with_models(
    operations: Vec<Operation>,
    models: &[(&str, serde_json::Value)],
) -> ApiDefinition {
    ApiDefinition {
        models: models
            .iter()
            .map(|(name, schema)| ((*name).to_owned(), schema.clone()))
            .collect(),
        operations,
    }
}

#[test]
fn accepts_declared_models_and_output_schema() {
    let models = [
        (
            "Status",
            serde_json::json!({"type": "string", "enum": ["ready", "empty"]}),
        ),
        (
            "Item",
            serde_json::json!({
                "type": "object",
                "required": ["id", "title", "status"],
                "properties": {
                    "id": {"type": "string", "format": "uuid"},
                    "title": {"type": ["string", "null"]},
                    "status": {"$ref": "#/models/Status"},
                    "count": {"type": "integer", "minimum": 0, "maximum": 100},
                    "metadata": {}
                }
            }),
        ),
        (
            "ItemList",
            serde_json::json!({
                "type": "array",
                "items": {"$ref": "#/models/Item"}
            }),
        ),
    ];
    let mut operation = read_operation("list_items");
    operation.output_schema = Some("ItemList".to_owned());
    hydra_core::validate::validate_definition(&definition_with_models(vec![operation], &models))
        .expect("a fully declared model set must pass validation");
}

#[test]
fn rejects_invalid_model_name() {
    let error = hydra_core::validate::validate_definition(&definition_with_models(
        vec![read_operation("list_items")],
        &[("thread", serde_json::json!({"type": "string"}))],
    ))
    .expect_err("a non-PascalCase model name must be rejected");
    assert!(
        error
            .to_string()
            .contains("model name must be a PascalCase identifier"),
        "unexpected diagnostic: {error}"
    );
}

#[test]
fn rejects_unsupported_keyword_with_model_and_path() {
    let error = hydra_core::validate::validate_definition(&definition_with_models(
        vec![read_operation("list_items")],
        &[(
            "Item",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "title": {"oneOf": [{"type": "string"}, {"type": "null"}]}
                }
            }),
        )],
    ))
    .expect_err("an unsupported schema keyword must be rejected");
    let message = error.to_string();
    assert!(
        message.contains("model Item uses unsupported keyword `oneOf` at /properties/title"),
        "unexpected diagnostic: {message}"
    );
}

#[test]
fn rejects_external_and_undeclared_refs() {
    let external = hydra_core::validate::validate_definition(&definition_with_models(
        vec![read_operation("list_items")],
        &[(
            "Item",
            serde_json::json!({
                "type": "object",
                "properties": {"status": {"$ref": "https://example.test/schema.json"}}
            }),
        )],
    ))
    .expect_err("an external $ref must be rejected");
    assert!(
        external
            .to_string()
            .contains("must be exactly #/models/<Name>: https://example.test/schema.json"),
        "unexpected diagnostic: {external}"
    );

    let undeclared = hydra_core::validate::validate_definition(&definition_with_models(
        vec![read_operation("list_items")],
        &[(
            "Item",
            serde_json::json!({
                "type": "object",
                "properties": {"status": {"$ref": "#/models/Missing"}}
            }),
        )],
    ))
    .expect_err("a $ref to an undeclared model must be rejected");
    assert!(
        undeclared
            .to_string()
            .contains("names undeclared model: Missing"),
        "unexpected diagnostic: {undeclared}"
    );
}

#[test]
fn rejects_unsupported_types_and_enum_mismatches() {
    let unsupported_type = hydra_core::validate::validate_definition(&definition_with_models(
        vec![read_operation("list_items")],
        &[("Item", serde_json::json!({"type": "date"}))],
    ))
    .expect_err("an unsupported JSON Schema type must be rejected");
    assert!(
        unsupported_type
            .to_string()
            .contains("unsupported JSON Schema type `date`"),
        "unexpected diagnostic: {unsupported_type}"
    );

    let enum_mismatch = hydra_core::validate::validate_definition(&definition_with_models(
        vec![read_operation("list_items")],
        &[(
            "Status",
            serde_json::json!({"type": "string", "enum": ["ready", 1]}),
        )],
    ))
    .expect_err("an enum value outside its declared type must be rejected");
    assert!(
        enum_mismatch
            .to_string()
            .contains("enum value 1 at / is inconsistent with its declared type"),
        "unexpected diagnostic: {enum_mismatch}"
    );
}

#[test]
fn rejects_structural_keywords_without_matching_type() {
    let non_boolean_additional =
        hydra_core::validate::validate_definition(&definition_with_models(
            vec![read_operation("list_items")],
            &[(
                "Item",
                serde_json::json!({
                    "type": "object",
                    "additionalProperties": "sometimes"
                }),
            )],
        ))
        .expect_err("non-boolean additionalProperties must be rejected");
    assert!(
        non_boolean_additional
            .to_string()
            .contains("additionalProperties at / must be a boolean"),
        "unexpected diagnostic: {non_boolean_additional}"
    );

    let tuple_items = hydra_core::validate::validate_definition(&definition_with_models(
        vec![read_operation("list_items")],
        &[(
            "Item",
            serde_json::json!({
                "type": "array",
                "items": [{"type": "string"}, {"type": "integer"}]
            }),
        )],
    ))
    .expect_err("tuple items must be rejected");
    assert!(
        tuple_items
            .to_string()
            .contains("items at / must be an object schema; tuple items are unsupported"),
        "unexpected diagnostic: {tuple_items}"
    );
}

#[test]
fn rejects_missing_output_schema_and_raw_operation_declarations() {
    let mut operation = read_operation("list_items");
    operation.output_schema = Some("Missing".to_owned());
    let missing = hydra_core::validate::validate_definition(&definition(vec![operation]))
        .expect_err("an output_schema naming no declared model must be rejected");
    assert!(
        missing
            .to_string()
            .contains("operation list_items output_schema names undeclared model: Missing"),
        "unexpected diagnostic: {missing}"
    );

    let mut operation = read_operation("ingest_hook");
    operation.raw_request = true;
    operation.surfaces = Some(vec![hydra_core::Surface::Http]);
    operation.output_schema = Some("Item".to_owned());
    let raw = hydra_core::validate::validate_definition(&definition_with_models(
        vec![operation],
        &[("Item", serde_json::json!({"type": "string"}))],
    ))
    .expect_err("output_schema on a raw operation must be rejected");
    assert!(
        raw.to_string()
            .contains("declares output_schema but uses raw_request"),
        "unexpected diagnostic: {raw}"
    );
}

#[test]
fn rejects_model_generated_identifier_collisions() {
    for (model_name, operation_name, message) in [
        (
            "JsonValue",
            "list_items",
            "collides with generated TypeScript identifier",
        ),
        (
            "ListItemsParams",
            "list_items",
            "collides with generated TypeScript identifier",
        ),
    ] {
        let error = hydra_core::validate::validate_definition(&definition_with_models(
            vec![read_operation(operation_name)],
            &[(model_name, serde_json::json!({"type": "string"}))],
        ))
        .unwrap_err();
        assert!(
            error.to_string().contains(message),
            "unexpected diagnostic for {model_name}: {error}"
        );
    }
}

#[test]
fn rejects_reserved_generated_http_module_name_and_accepts_regular_name() {
    let reserved = definition(vec![read_operation("generated_router")]);
    let error = hydra_core::validate::validate_definition(&reserved)
        .expect_err("an operation name reserved by the generated HTTP module must be rejected");
    assert!(
        error
            .to_string()
            .contains("operation name is reserved by generated HTTP module: generated_router"),
        "unexpected diagnostic: {error}"
    );

    let valid = definition(vec![read_operation("read_items")]);
    hydra_core::validate::validate_definition(&valid)
        .expect("a regular operation name must pass validation");
}
