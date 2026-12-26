import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { readyThreadList } from "../src/models.ts";

const mcp = JSON.parse(
  readFileSync(new URL("../generated/mcp.json", import.meta.url), "utf8"),
);
const tool = mcp.tools.find((tool: { name: string }) => tool.name === "list_threads");
assert.ok(tool, "list_threads tool present");
const outputSchema = tool.outputSchema;
assert.ok(outputSchema, "list_threads declares a generated outputSchema");

type Schema = Record<string, unknown> | boolean;

function resolveSchema(root: Schema, reference: string): Schema {
  assert.ok(reference.startsWith("#/"), `local $ref expected: ${reference}`);
  let current: unknown = root;
  for (const token of reference.slice(2).split("/")) {
    assert.ok(current !== null && typeof current === "object", `unresolved $ref ${reference}`);
    current = (current as Record<string, unknown>)[token];
  }
  assert.ok(
    current !== null && typeof current === "object",
    `unresolved $ref ${reference}`,
  );
  return current as Schema;
}

function valueMatchesType(value: unknown, kind: string): boolean {
  switch (kind) {
    case "object":
      return value !== null && typeof value === "object" && !Array.isArray(value);
    case "array":
      return Array.isArray(value);
    case "string":
      return typeof value === "string";
    case "boolean":
      return typeof value === "boolean";
    case "null":
      return value === null;
    case "number":
      return typeof value === "number";
    case "integer":
      return typeof value === "number" && Number.isInteger(value);
    default:
      return false;
  }
}

function validate(root: Schema, schema: Schema, value: unknown, path: string): void {
  if (typeof schema === "boolean" || Object.keys(schema).length === 0) {
    return;
  }
  if (typeof schema.$ref === "string") {
    validate(root, resolveSchema(root, schema.$ref), value, schema.$ref);
    return;
  }
  if (Array.isArray(schema.enum) && !schema.enum.some((item) => item === value)) {
    throw new Error(`${path}: ${JSON.stringify(value)} is not a declared enum value`);
  }
  if (schema.type !== undefined) {
    const types = Array.isArray(schema.type) ? schema.type : [schema.type];
    if (!types.some((kind: string) => valueMatchesType(value, kind))) {
      throw new Error(`${path}: ${JSON.stringify(value)} does not match ${JSON.stringify(schema.type)}`);
    }
  }
  if (value !== null && typeof value === "object" && !Array.isArray(value)) {
    const record = value as Record<string, unknown>;
    const properties = (schema.properties ?? {}) as Record<string, Schema>;
    const required = (schema.required ?? []) as string[];
    for (const field of required) {
      if (!(field in record)) {
        throw new Error(`${path}: missing required field ${field}`);
      }
    }
    for (const [field, fieldValue] of Object.entries(record)) {
      if (propertySchema(properties, field) !== undefined) {
        validate(root, propertySchema(properties, field) as Schema, fieldValue, `${path}/properties/${field}`);
      } else if (schema.additionalProperties !== true) {
        throw new Error(`${path}: undeclared field ${field}`);
      }
    }
  }
  if (Array.isArray(value) && schema.items !== undefined) {
    value.forEach((item, index) => validate(root, schema.items as Schema, item, `${path}/${index}`));
  }
  if (typeof value === "number") {
    if (typeof schema.minimum === "number" && value < schema.minimum) {
      throw new Error(`${path}: ${value} is below minimum ${schema.minimum}`);
    }
    if (typeof schema.maximum === "number" && value > schema.maximum) {
      throw new Error(`${path}: ${value} exceeds maximum ${schema.maximum}`);
    }
  }
}

function propertySchema(properties: Record<string, Schema>, field: string): Schema | undefined {
  return Object.hasOwn(properties, field) ? properties[field] : undefined;
}

/** Serialize the typed fixture through JSON, as a fetch response would arrive. */
function serializedThreadList(): unknown {
  return JSON.parse(JSON.stringify(readyThreadList()));
}

test("typed ThreadList serialization matches the generated MCP outputSchema", () => {
  validate(outputSchema, outputSchema, serializedThreadList(), "outputSchema");
});

test("truth check fails on an undeclared extra field", () => {
  const value = serializedThreadList() as Array<Record<string, unknown>>;
  value[0].unexpected = true;
  assert.throws(
    () => validate(outputSchema, outputSchema, value, "outputSchema"),
    /undeclared field unexpected/,
  );
});

test("truth check fails on a missing required field", () => {
  const value = serializedThreadList() as Array<Record<string, unknown>>;
  delete value[0].status;
  assert.throws(
    () => validate(outputSchema, outputSchema, value, "outputSchema"),
    /missing required field status/,
  );
});

test("truth check fails on a wrong primitive type", () => {
  const value = serializedThreadList() as Array<Record<string, unknown>>;
  value[0].last_message_at = 42;
  assert.throws(
    () => validate(outputSchema, outputSchema, value, "outputSchema"),
    /does not match/,
  );
});

test("truth check fails on an undeclared enum value", () => {
  const value = serializedThreadList() as Array<Record<string, unknown>>;
  value[0].status = "stale";
  assert.throws(
    () => validate(outputSchema, outputSchema, value, "outputSchema"),
    /not a declared enum value/,
  );
});

test("truth check fails on a nullability mismatch", () => {
  const value = serializedThreadList() as Array<Record<string, unknown>>;
  value[0].title = 42;
  assert.throws(
    () => validate(outputSchema, outputSchema, value, "outputSchema"),
    /does not match/,
  );
});

test("truth check fails when an optional field serializes as null", () => {
  const value = serializedThreadList() as Array<Record<string, unknown>>;
  value[0].provider_instance = null;
  assert.throws(
    () => validate(outputSchema, outputSchema, value, "outputSchema"),
    /does not match/,
  );
});
