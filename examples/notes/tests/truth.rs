//! Consumer truth test for the declared `Stats` response schema.
//!
//! The check validates a real `serde_json` serialization of the domain value
//! (`serde_json::to_value(Stats)`) against `generated/contract.json`; it never
//! validates a hand-written JSON literal that bypasses the serializer. The
//! validator intentionally implements only Hydra's declared JSON Schema
//! subset, so this example adds no runtime or validator dependency to the
//! consumer crate.

use notes_example::{AppState, Stats, StatsStatus};
use serde_json::{Value, json};

/// Resolve one schema and validate a serialized value against it.
fn validate_contract(contract: &Value, pointer: &str, value: &Value) -> Result<(), String> {
    let schema = contract
        .pointer(pointer)
        .ok_or_else(|| format!("contract has no schema at {pointer}"))?;
    validate_schema(contract, schema, value, pointer)
}

/// Minimal validator for the declared response-schema subset.
fn validate_schema(root: &Value, schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let Some(object) = schema.as_object() else {
        return Err(format!("{path}: schema is not an object"));
    };
    if object.is_empty() {
        return Ok(());
    }
    if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
        let pointer = reference
            .strip_prefix('#')
            .ok_or_else(|| format!("{path}: unsupported $ref {reference}"))?;
        let resolved = root
            .pointer(pointer)
            .ok_or_else(|| format!("{path}: unresolved $ref {reference}"))?;
        return validate_schema(root, resolved, value, reference);
    }
    if let Some(enum_values) = object.get("enum").and_then(Value::as_array)
        && !enum_values.contains(value)
    {
        return Err(format!("{path}: {value} is not a declared enum value"));
    }
    if let Some(declared_types) = object.get("type") {
        let types: Vec<&str> = match declared_types {
            Value::String(kind) => vec![kind.as_str()],
            Value::Array(kinds) => kinds.iter().filter_map(Value::as_str).collect(),
            _ => return Err(format!("{path}: malformed type declaration")),
        };
        if !types.iter().any(|kind| value_matches_type(value, kind)) {
            return Err(format!(
                "{path}: {value} does not match declared type {declared_types}"
            ));
        }
    }
    match value {
        Value::Object(fields) => {
            let properties = object.get("properties").and_then(Value::as_object);
            if let Some(required) = object.get("required").and_then(Value::as_array) {
                for required in required.iter().filter_map(Value::as_str) {
                    if !fields.contains_key(required) {
                        return Err(format!("{path}: missing required field {required}"));
                    }
                }
            }
            if let Some(properties) = properties {
                for (field, field_value) in fields {
                    if let Some(field_schema) = properties.get(field) {
                        validate_schema(
                            root,
                            field_schema,
                            field_value,
                            &format!("{path}/properties/{field}"),
                        )?;
                    } else if object.get("additionalProperties").and_then(Value::as_bool)
                        != Some(true)
                    {
                        return Err(format!("{path}: undeclared field {field}"));
                    }
                }
            } else if object.get("additionalProperties").and_then(Value::as_bool) != Some(true) {
                // A closed object with no declared properties accepts no keys.
                if let Some((field, _)) = fields.iter().next() {
                    return Err(format!("{path}: undeclared field {field}"));
                }
            }
        }
        Value::Array(items) => {
            if let Some(items_schema) = object.get("items") {
                for (index, item) in items.iter().enumerate() {
                    validate_schema(root, items_schema, item, &format!("{path}/{index}"))?;
                }
            }
        }
        Value::Number(number) => {
            if let Some(minimum) = object.get("minimum").and_then(Value::as_f64)
                && number.as_f64().is_none_or(|number| number < minimum)
            {
                return Err(format!("{path}: {number} is below minimum {minimum}"));
            }
            if let Some(maximum) = object.get("maximum").and_then(Value::as_f64)
                && number.as_f64().is_none_or(|number| number > maximum)
            {
                return Err(format!("{path}: {number} exceeds maximum {maximum}"));
            }
        }
        _ => {}
    }
    Ok(())
}

fn value_matches_type(value: &Value, kind: &str) -> bool {
    match (kind, value) {
        ("object", Value::Object(_))
        | ("array", Value::Array(_))
        | ("string", Value::String(_))
        | ("boolean", Value::Bool(_))
        | ("null", Value::Null)
        | ("number", Value::Number(_)) => true,
        ("integer", Value::Number(number)) => {
            number.as_f64().is_some_and(|number| number.fract() == 0.0)
        }
        _ => false,
    }
}

fn fixture_stats() -> Stats {
    Stats {
        count: 2,
        chars: 40,
        status: StatsStatus::Ready,
        last_compacted_at: None,
        cache_hit: None,
        metadata: json!({"source": "notes-fixture"}),
    }
}

fn serialized_stats() -> Value {
    serde_json::to_value(fixture_stats()).expect("real Stats value serializes")
}

#[test]
fn serialized_stats_matches_declared_contract_schema() {
    let contract: Value = serde_json::from_str(include_str!("../generated/contract.json"))
        .expect("generated contract is valid JSON");
    let value = serialized_stats();
    validate_contract(&contract, "/models/Stats", &value)
        .expect("a real serialized Stats value must match its declared model");

    // Exercise a second real serialization: an empty store and a cached
    // answer. Optional fields stay absent; nullable fields stay null.
    let empty = Stats {
        count: 0,
        chars: 0,
        status: StatsStatus::Empty,
        last_compacted_at: None,
        cache_hit: Some(true),
        metadata: Value::Null,
    };
    let value = serde_json::to_value(empty).expect("empty Stats serializes");
    validate_contract(&contract, "/models/Stats", &value)
        .expect("an empty-store Stats value must match its declared model");
    assert!(
        value.get("cache_hit").is_some(),
        "optional cache_hit is present in this edge value"
    );
    assert!(
        value["last_compacted_at"].is_null(),
        "nullable last_compacted_at stays null"
    );
}

#[test]
fn truth_check_fails_on_undeclared_extra_field() {
    let contract: Value = serde_json::from_str(include_str!("../generated/contract.json")).unwrap();
    let mut value = serialized_stats();
    value["unexpected"] = json!(true);
    let error = validate_contract(&contract, "/models/Stats", &value)
        .expect_err("a closed object must reject an undeclared field");
    assert!(error.contains("undeclared field unexpected"), "{error}");
}

#[test]
fn truth_check_fails_on_missing_required_field() {
    let contract: Value = serde_json::from_str(include_str!("../generated/contract.json")).unwrap();
    let mut value = serialized_stats();
    value
        .as_object_mut()
        .unwrap()
        .remove("status")
        .expect("fixture has status");
    let error = validate_contract(&contract, "/models/Stats", &value)
        .expect_err("a missing required field must fail");
    assert!(error.contains("missing required field status"), "{error}");
}

#[test]
fn truth_check_fails_on_wrong_type_and_enum_value() {
    let contract: Value = serde_json::from_str(include_str!("../generated/contract.json")).unwrap();
    let mut wrong_type = serialized_stats();
    wrong_type["chars"] = json!("many");
    let error = validate_contract(&contract, "/models/Stats", &wrong_type)
        .expect_err("a wrong primitive type must fail");
    assert!(error.contains("does not match declared type"), "{error}");

    let mut wrong_enum = serialized_stats();
    wrong_enum["status"] = json!("stale");
    let error = validate_contract(&contract, "/models/Stats", &wrong_enum)
        .expect_err("an undeclared enum value must fail");
    assert!(error.contains("not a declared enum value"), "{error}");
}

#[test]
fn truth_check_fails_on_nullability_and_optional_null() {
    let contract: Value = serde_json::from_str(include_str!("../generated/contract.json")).unwrap();
    let mut wrong_nullability = serialized_stats();
    wrong_nullability["last_compacted_at"] = json!(42);
    let error = validate_contract(&contract, "/models/Stats", &wrong_nullability)
        .expect_err("a non-string non-null value must fail a nullable string");
    assert!(error.contains("does not match declared type"), "{error}");

    let mut optional_null = serialized_stats();
    optional_null["cache_hit"] = Value::Null;
    let error = validate_contract(&contract, "/models/Stats", &optional_null)
        .expect_err("an optional field serialized as null must fail when it is not nullable");
    assert!(error.contains("does not match declared type"), "{error}");
}

#[tokio::test]
async fn declared_tool_schema_is_projected_and_operation_dispatch_is_real() {
    // The MCP tool carries the same declaration as a self-contained schema,
    // and the HTTP surface returns the real serializer's output.
    let mcp: Value = serde_json::from_str(include_str!("../generated/mcp.json"))
        .expect("generated MCP document is valid JSON");
    let tool = mcp["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "note_stats")
        .expect("note_stats tool exists");
    assert_eq!(tool["outputSchema"]["$ref"], "#/$defs/Stats");

    let state = AppState::with_fixtures();
    let value = notes_example::execute_operation(
        &state,
        "note_stats",
        notes_example::generated::GeneratedOperationInput {
            path: std::collections::BTreeMap::new(),
            query: std::collections::BTreeMap::new(),
            body: Value::Null,
        },
    )
    .await
    .expect("note_stats dispatch succeeds");
    let contract: Value = serde_json::from_str(include_str!("../generated/contract.json")).unwrap();
    validate_contract(&contract, "/models/Stats", &value)
        .expect("the operation's real dispatch result matches the declared model");
}
