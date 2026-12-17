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
    ApiDefinition { operations }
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
