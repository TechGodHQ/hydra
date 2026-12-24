# Design: declared operation response schemas

## Context

At `caa22f2` (the ticket's `d69d258` premises plus HYDRA-41 `d644b00`,
"generate opt-in describe contract surfaces" — the source of the
`examples/notes/generated/contract.json` this design cites, which does not
exist at `d69d258` — and HYDRA-44's release-metadata preparation):

- `crates/hydra-core/src/lib.rs:78` declares `pub output_type: String` — free
  text with no referent check.
- `crates/hydra-core/src/validate.rs:716-725` collects output names only to
  reject TypeScript identifier collisions; it never requires a declared shape.
- `crates/hydra-codegen/src/lib.rs` generates `mcp.json` with `name`,
  `description` and `inputSchema` only; `hydra-mcp-http`
  (`src/lib.rs:26`, `:394`) speaks `2026-07-28` and returns
  `structuredContent`, while `hydra-mcp-stdio` (`src/lib.rs:22`) speaks
  `2024-11-05`, whose tool entry has no `outputSchema`.
- The generated TypeScript client emits
  `export type Note = Record<string, unknown>;` and maps
  `RetainedPage<T>` to `unknown` (`ts_output_type`).
- `generated/contract.json` (HYDRA-41) records `output_type` as a string and
  explicitly infers no schema.
- Input-side precedent: HYDRA-6 made `json` parameters carry a declared JSON
  Schema, never an inferred one.
- Iris's `Thread`, `Contact`, `RetainedPage<T>`, `SnapshotMetadata` and
  `CoverageSummary` are the hand-worked consumer case (see below).

The problem is not that a schema is missing; it is that there is no declared,
machine-checkable source for one. A generated schema needs consumer Rust
types Hydra cannot read; a hand-written schema without a truth check is worse
than none. This design makes the schema explicit, projects it onto all
schema-aware surfaces, and gives each consumer one concrete way to keep it
true.

## Decision

Add two optional fields to the definition model:

1. A top-level `models:` mapping from model name to a JSON Schema value.
2. A per-operation `output_schema:` naming exactly one model in that map.

`output_schema` is authoritative for response shape. `output_type` remains
the human-readable label and is never parsed to derive a response schema; the
existing TypeScript alias resolution of `output_type` (which maps a named
type to its opaque or declared alias) is unchanged. Both fields default to
absent, so every existing definition deserializes and regenerates
byte-identically.

```yaml
models:
  Thread:
    type: object
    additionalProperties: false
    required: [id, source, source_id, title, participants, last_message_at, unread_count, metadata]
    properties:
      id: { type: string, format: uuid }
      source: { type: string }
      provider_instance: { type: string }
      source_id: { type: string }
      title: { type: [string, "null"] }
      participants:
        type: array
        items: { $ref: "#/models/Contact" }
      last_message_at: { type: string, format: date-time }
      unread_count: { type: [integer, "null"], minimum: 0 }
      metadata: {}
  ThreadList:
    type: array
    items: { $ref: "#/models/Thread" }

operations:
  - name: list_threads
    description: List conversation threads across configured provider instances.
    method: GET
    path: /threads
    read: true
    output_type: Vec<Thread>
    output_schema: ThreadList
    parameters:
      - { name: limit, description: Maximum number of threads to return., type: u32, required: false, location: query }
```

### Model names

Model names are `snake_case`-free PascalCase identifiers matching
`[A-Z][A-Za-z0-9_]*`. They occupy the generated TypeScript type namespace and
must not collide with generated identifiers (`JsonValue`, `ClientOptions`,
`ApiError`, the client class name, `SseFrame` and `SseStream` when any SSE
operation is present, or any `<Operation>Params`, `<Operation>Result`,
`<Operation>Event` name). Collisions are rejected at generation time, never
renamed silently.

Model names are not inferred from `output_type`, and one model may be reused
by any number of operations.

### Supported JSON Schema subset

Hydra validates and emits a deliberately small, deterministic JSON Schema
subset (draft 2020-12 vocabulary):

- `type`: one of `object`, `array`, `string`, `integer`, `number`,
  `boolean`, `null`, or an array of those names (for nullable and
  primitive-union fields).
- `properties`, `required`, `items`.
- `additionalProperties`: boolean only.
- `enum`: a non-empty array of JSON scalars consistent with `type`.
- `$ref`: exactly `#/models/<Name>`.
- `description` (string), `format` (annotation only: `uuid`, `date-time`,
  `uri`), `minimum`/`maximum` (numbers, for bounded integers).
- An empty schema `{}` meaning "any JSON value".

Everything else — `oneOf`, `anyOf`, `allOf`, `not`, `if`/`then`/`else`,
`patternProperties`, `propertyNames`, `dependentSchemas`, tuple `items`,
`$id`/external refs — is rejected with a named error that points at the model
name and JSON path. Enum unions cover the first consumers' needs; a wider
subset is a later, separately gated capability.

`$ref` cycles are allowed (JSON Schema supports recursive schemas; the
TypeScript emitter can emit recursive interfaces). Emission never dereferences
recursively at generation time beyond the reference graph, so cycles cannot
hang codegen.

### Object closure and free-form data

Object schemas are **closed by default**: when `additionalProperties` is
absent on an object schema, Hydra treats it as `false` and emits the explicit
`"additionalProperties": false`. This follows "validation is the product":
every response field is declared, and an undeclared field is a caught defect,
not silent drift.

An open object is an explicit declaration: `additionalProperties: true`.
Free-form JSON (Iris's `metadata: serde_json::Value`) is declared as `{}` or
`{ "description": "..." }`, which accepts any JSON value including null,
arrays and scalars.

### Optional vs nullable

The two mechanics are distinct and must both be expressible:

- **Nullable**: the field is always present and may be `null` — keep it in
  `required` and include `"null"` in `type`.
- **Optional**: the field may be absent — omit it from `required`.
- **Optional and nullable**: omit from `required` and include `"null"`.

Consumers must model the real serializer. Iris's `Thread.title:
Option<String>` serializes as `"title": null`, so the schema lists `title` as
required and nullable. `Thread.provider_instance` uses
`skip_serializing_if = "Option::is_none"`, so the schema leaves it out of
`required` and types it as a string — it is absent, never null.

### Lists, wrappers, SSE payloads and no-output operations

- **Lists** are ordinary schemas: a model may be an array
  (`ThreadList` above) or contain array properties. An operation points at
  the list model, not at its element.
- **Generic wrappers** such as `RetainedPage<Thread>` are declared as
  concrete named models. Hydra does not instantiate generics: a wrapper used
  with several item types declares one composition model per instantiation
  (`RetainedPageThread`, `RetainedPageMessage`, ...), each composing the
  wrapper fields and `$ref`-ing its item model. This is more verbose than a
  type-parameter system but keeps every name and shape declared, keeps
  validation simple, and produces readable MCP/TypeScript output.
- **SSE operations** (`delivery: sse`) may declare `output_schema` as the
  schema of the JSON value carried in each event's `data:` field. It does
  not change frame parsing: the TypeScript client still returns
  uninterpreted `SseFrame` records, and the schema is exposed in
  `contract.json` plus one named TypeScript payload alias
  (`<Operation>Event`). SSE stays out of MCP.
- **No-output operations** (`output_type: "()"`) simply omit
  `output_schema`; they keep today's void behavior and gain no schema
  artifacts. A project may declare a `Unit` model as `{"type": "null"}` if it
  wants an explicit empty payload, but no surface is required to project it.

`output_schema` is invalid on `raw_request` and `raw_response` operations:
their HTTP body is exact consumer bytes, not a JSON value, so a response
schema would be a false claim. It is valid on CLI-only operations for
contract documentation, even though no MCP/TypeScript artifact is generated
for them.

## Surface projections

### contract.json (HYDRA-41 opt-in describe surfaces)

When at least one model is declared, the contract document gains a
top-level `models` object sorted by model name, and each declaring operation
gains `"output_schema": "<Name>"`. Keys are emitted in canonical order so
two generation passes are byte-identical; `$ref` values stay
`#/models/<Name>` and resolve inside the same document.

To preserve byte identity for projects that declare nothing:

- `models` is omitted when the map is empty;
- `output_schema` is omitted per operation when undeclared.

The readable `describe` text is unchanged (its JSON form already exposes the
full contract); this avoids churning generated `cli.rs` bytes for every
existing describe project.

### mcp.json

Each unary tool generated from an operation with `output_schema` gains an
`outputSchema`. The value is a self-contained draft 2020-12 document:

- `$schema` names draft 2020-12;
- the transitive closure of referenced models is embedded under `$defs`
  (sorted by name);
- references are rewritten from `#/models/<Name>` to `#/$defs/<Name>`;
- a root `$ref` (or the root schema itself when the model has no refs) is
  emitted.

Tools with no declaration are unchanged. SSE operations are already excluded
from MCP. The `hydra-mcp-http` runtime keeps returning `structuredContent`
and does not validate at request time; clients and consumer tests can now
validate the value against the tool's own `outputSchema`.
`hydra-mcp-stdio` continues to pass tool objects through opaquely; its
`2024-11-05` protocol has no `outputSchema` semantics.

### TypeScript client

For every model reachable from an operation that generates the TS client and
declares `output_schema`, the emitter generates a named declaration in sorted
model-name order, replacing the opaque `Record<string, unknown>` alias for
that name:

- object → `export interface Name { ... }`;
- array → `export type Name = ElementType[]`;
- enum → `export type Name = "a" | "b"`;
- `string`/`integer`/`number`/`boolean`/`null` → the corresponding primitive
  (integers as `number`, with the existing exact-precision caveat);
- `$ref` → the referenced type name;
- nullable → `| null`; optional → `?`; optional+nullable → `?: T | null`;
- open object → an index signature (`[key: string]: JsonValue`);
- free-form `{}` → `JsonValue`.

Operation result aliases reference the declared model (`export type
ListThreadsResult = ThreadList;`). Operations without a declaration keep
today's opaque aliases. If a model name is declared, every generated
`output_type` reference to that same identifier resolves to the declared
model; a project that declares no schemas regenerates with no diff (the
byte-identity promise is per project, not per operation, because a shared
type name becomes one declaration). Validation rejects a model name that
collides with the generated identifiers listed above.

SSE methods keep returning `AsyncIterable<SseFrame>`; a declared payload
schema adds only `export type <Operation>Event = <Model>;`.

## Keeping a declared schema true

A declaration is only useful if a real response is checked against it. The
product behavior is:

1. Hydra validates schema structure, references, subset keywords and
   identifier collisions at `write`/`check` time. This proves the declaration
   is well-formed, not that it matches a response.
2. Every consumer that declares `output_schema` must add a CI test that
   serializes at least one real value of the operation's response type and
   validates it against the emitted schema (the `models` entry in
   `contract.json`, or the same schema as embedded in `mcp.json`). The test
   must fail on:
   - an undeclared extra field (closed schemas),
   - a missing required field,
   - a wrong primitive type or enum value,
   - a nullability mismatch,
   - an optional field serialized as `null` when the schema says it is
     absent-or-string.
3. The fixture must cover the operation's real serialization path
   (`serde_json::to_value` on the actual domain value for Rust consumers, the
   typed dispatch result for TypeScript fixtures), not a hand-written literal
   that bypasses the serializer. At least one edge value (empty list, null
   optional, or free-form metadata) should be exercised where the operation
   can produce one.
4. An operation with `output_schema` but no truth test in its consumer is an
   incomplete adoption; the consumer's adoption PR must include both.

Hydra's own implementation gate must demonstrate the pattern in
`examples/notes` (Rust serialization) and `examples/ts-client` (TypeScript
validation), not only Hydra-side structure tests. No JSON Schema validator is
added to `hydra-core`; consumers use their ecosystem's validator as a
dev-dependency, keeping the runtime crates dependency-light and keeping the
check at the consumer boundary.

## Migration

Adoption is opt-in per operation:

1. Declare `models` for the response types.
2. Add `output_schema` to one operation and regenerate.
3. Add the consumer-CI truth test for that operation.
4. Repeat per operation; other operations regenerate with no artifact diff.

A project that declares nothing produces byte-identical `cli.rs`, `http.rs`,
`mcp.json`, `ts-client/index.ts` and (where enabled) `contract.json`.
Generated artifacts are still committed and `hydra check` still fails on
stale output.

Effects on consumers from `docs/consumer-compatibility.md`:

- **Iris** — the intended first consumer and IRIS-103's dependency. It adds
  `Thread`, `Contact`, `RetainedPage<Thread>`-family and metadata/coverage
  models, declares them on the operations it adopts, and adds serialization
  truth tests. This proposal alone changes nothing in Iris; adoption after a
  separately authorized Hydra release is Iris-scoped work.
- **Rite, Litany, GitSpin, Docket** — direct Cargo consumers; no change is
  required. Their YAML definitions keep loading (both new fields are
  serde-defaulted), and undeclared operations regenerate identically. Each
  opts in when its own ticket authorizes adoption.
- **GlotCap core** — generated-artifact-only consumer pinned to a CI Hydra
  ref; no change unless its workflow ref advances and its definition declares
  schemas. Its committed artifacts are untouched by this change.
- **GlotCap web, Alice Board, Creed, AnkiMCP, Iris Clients, PostGhost** — no
  Hydra code dependency per the inventory; unaffected.
- **Hydra examples** — `examples/notes` gains demonstration models and truth
  tests in the implementation PR; `examples/security-scan` and
  `examples/ts-client` gain check demonstrations, with their existing
  artifacts byte-identical when they declare nothing.

No release, tag, publication, deployment or consumer repin is authorized by
this change. Consumers can adopt only after a released Hydra version contains
the capability, under their own tickets.

## Compatibility and extra fields

Response schema evolution follows these rules:

- **Closed objects by default.** A closed object's declared field set is the
  contract. An undeclared field in a real response is drift and fails the
  truth check.
- **Adding a field.** Adding a field that is not declared is invalid drift.
  Declaring it as an **optional** field is a non-breaking additive change for
  consumers that regenerate before the producer serves it. Declaring it as
  **required** is a breaking change.
- **Open objects** (`additionalProperties: true`) may gain optional fields
  without a schema change; adding a required field is still breaking.
- **Removing or renaming** any declared field is breaking.
- **Type, nullability and enum narrowing** (for example string → number,
  nullable → non-null, removing an enum value) is breaking. Widening that
  accepts previously valid values is non-breaking.
- **Free-form `{}`** fields are outside the field contract by declaration;
  adding data inside them is never a schema change.

Because generated TypeScript types are structural, additive optional fields
do not break readers that ignore unknown properties; the closed-schema truth
check is what forces the declaration to move in lockstep with the producer.

## Worked example: Iris `Thread` and `RetainedPage<Thread>`

Iris model source at `crates/iris-core/src/model.rs` (`Thread`, `Contact`),
`crates/iris-core/src/retained.rs` (`RetainedPage`, `SnapshotMetadata`,
`CoverageSummary`, enums), with serialization from serde.

### Declaration (excerpt)

```yaml
models:
  Contact:
    type: object
    additionalProperties: false
    required: [id, source, source_id, display_name, avatar_url, metadata]
    properties:
      id: { type: string, format: uuid }
      source: { type: string }
      provider_instance: { type: string }
      source_id: { type: string }
      display_name: { type: [string, "null"] }
      avatar_url: { type: [string, "null"] }
      metadata: {}
  Thread:
    type: object
    additionalProperties: false
    required: [id, source, source_id, title, participants, last_message_at, unread_count, metadata]
    properties:
      id: { type: string, format: uuid }
      source: { type: string }
      provider_instance: { type: string }
      source_id: { type: string }
      title: { type: [string, "null"] }
      participants: { type: array, items: { $ref: "#/models/Contact" } }
      last_message_at: { type: string, format: date-time }
      unread_count: { type: [integer, "null"], minimum: 0 }
      metadata: {}
  ThreadList:
    type: array
    items: { $ref: "#/models/Thread" }
  SnapshotMetadata:
    type: object
    additionalProperties: false
    required: [schema_version, commit_generation, captured_at]
    properties:
      schema_version: { type: string }
      commit_generation: { type: integer, minimum: 0 }
      captured_at: { type: string, format: date-time }
  CoverageStatus:
    type: string
    enum: [complete, partial, not_acquired]
  AttachmentContentStatus:
    type: string
    enum: [complete, reference_only, mixed, not_applicable]
  CoverageSummary:
    type: object
    additionalProperties: false
    required: [status, as_of_generation, oldest_available_at, newest_available_at, attachment_content, reason]
    properties:
      status: { $ref: "#/models/CoverageStatus" }
      as_of_generation: { type: integer, minimum: 0 }
      oldest_available_at: { type: [string, "null"], format: date-time }
      newest_available_at: { type: [string, "null"], format: date-time }
      attachment_content: { $ref: "#/models/AttachmentContentStatus" }
      reason: { type: [string, "null"] }
  RetainedPageThread:
    type: object
    additionalProperties: false
    required: [items, next_cursor, snapshot, coverage]
    properties:
      items: { type: array, items: { $ref: "#/models/Thread" } }
      next_cursor: { type: [string, "null"] }
      snapshot: { $ref: "#/models/SnapshotMetadata" }
      coverage: { $ref: "#/models/CoverageSummary" }
```

Operations: `list_threads` (`output_type: Vec<Thread>`,
`output_schema: ThreadList`) and `list_threads_v2`
(`output_type: RetainedPage<Thread>`, `output_schema: RetainedPageThread`).

### contract.json excerpt

```json
{
  "models": {
    "Contact": { "additionalProperties": false, "properties": { "..." : {} }, "required": ["..."], "type": "object" },
    "RetainedPageThread": {
      "additionalProperties": false,
      "properties": {
        "coverage": { "$ref": "#/models/CoverageSummary" },
        "items": { "items": { "$ref": "#/models/Thread" }, "type": "array" },
        "next_cursor": { "type": ["string", "null"] },
        "snapshot": { "$ref": "#/models/SnapshotMetadata" }
      },
      "required": ["items", "next_cursor", "snapshot", "coverage"],
      "type": "object"
    }
  },
  "operations": [
    {
      "name": "list_threads_v2",
      "output_schema": "RetainedPageThread",
      "output_type": "RetainedPage<Thread>",
      "...": "unchanged fields"
    }
  ]
}
```

### mcp.json excerpt (`list_threads_v2` tool)

```json
{
  "name": "list_threads_v2",
  "description": "List retained threads from Iris-managed durable storage. ...",
  "inputSchema": { "...": "unchanged" },
  "outputSchema": {
    "$schema": "https://json-schema.org/draft/2020-12/schema",
    "$ref": "#/$defs/RetainedPageThread",
    "$defs": {
      "AttachmentContentStatus": { "enum": ["complete", "reference_only", "mixed", "not_applicable"], "type": "string" },
      "Contact": { "...": "same as declared, $refs rewritten" },
      "CoverageStatus": { "enum": ["complete", "partial", "not_acquired"], "type": "string" },
      "CoverageSummary": { "...": "same as declared, $refs rewritten" },
      "RetainedPageThread": { "...": "same as declared, $refs rewritten" },
      "SnapshotMetadata": { "...": "same as declared" },
      "Thread": { "...": "same as declared, $refs rewritten" }
    }
  }
}
```

`$defs` is sorted by name; refs use `#/$defs/<Name>`. Tools for operations
without a declaration keep exactly their current object; SSE operations do
not appear in MCP at all.

### TypeScript excerpt

```ts
export type AttachmentContentStatus = "complete" | "reference_only" | "mixed" | "not_applicable";

export interface Contact {
  id: string;
  source: string;
  provider_instance?: string;
  source_id: string;
  display_name: string | null;
  avatar_url: string | null;
  metadata: JsonValue;
}

export type CoverageStatus = "complete" | "partial" | "not_acquired";

export interface CoverageSummary {
  status: CoverageStatus;
  as_of_generation: number;
  oldest_available_at: string | null;
  newest_available_at: string | null;
  attachment_content: AttachmentContentStatus;
  reason: string | null;
}

export interface RetainedPageThread {
  items: Thread[];
  next_cursor: string | null;
  snapshot: SnapshotMetadata;
  coverage: CoverageSummary;
}

export interface SnapshotMetadata {
  schema_version: string;
  commit_generation: number;
  captured_at: string;
}

export interface Thread {
  id: string;
  source: string;
  provider_instance?: string;
  source_id: string;
  title: string | null;
  participants: Contact[];
  last_message_at: string;
  unread_count: number | null;
  metadata: JsonValue;
}

export type ThreadList = Thread[];

/** Result type declared as `Vec<Thread>` with schema `ThreadList`. */
export type ListThreadsResult = ThreadList;

/** Result type declared as `RetainedPage<Thread>` with schema `RetainedPageThread`. */
export type ListThreadsV2Result = RetainedPageThread;
```

`commit_generation` is a JSON integer that may exceed 2^53; the generated
header's existing exact-precision caveat applies, and the consumer may refine
that alias at its boundary.

### Truth-test sketch (illustrative; exact validator API per implementation ticket)

```rust
#[test]
fn declared_output_schema_matches_serialized_thread() {
    let contract: serde_json::Value =
        serde_json::from_str(include_str!("../generated/contract.json")).unwrap();
    // The whole contract is the schema document; Thread is selected by pointer,
    // so `#/models/Contact` and other references resolve against the contract
    // root instead of a detached model value.
    let validator = build_validator(&contract, "/models/Thread");
    let thread = Thread { /* real Iris Thread value */ };
    validator
        .validate(&serde_json::to_value(&thread).unwrap())
        .expect("serialized Thread must match the declared schema");
}
```

The test must fail when a field is added to `Thread` without updating the
model, when a nullable field becomes non-null (or vice versa), and when a
closed-object key is added or renamed.

## Alternatives considered

- **Generate schemas from the consumer's Rust types (option B).** Rejected:
  Hydra reads YAML and is language-neutral; reading consumer Rust types would
  invert the source of truth, add a compiler-aware dependency to generation,
  and break the "everything is declared" law. It also cannot serve
  non-Rust consumers (GlotCap core's generated-artifact path, TypeScript
  fixtures) in the same way.
- **Make an OpenAPI 3.1 document the source (option C).** Rejected for the
  same reason the ticket gives: OpenAPI has no place for CLI-only operations,
  MCP exposure or Hydra's CLI overrides, and would fork the single definition.
  A later projection from the models map to OpenAPI remains possible.
- **Keep free-text `output_type` and document shapes in prose.** Rejected:
  no surface can report fields, drift is invisible, and IRIS-103 stays
  blocked.
- **Require a schema on every operation immediately.** Rejected: destroys
  the per-operation migration promise and forces every consumer to change in
  one step. Optional declaration is the compatibility boundary.

## Risks and mitigations

- **Hand-written schemas drift.** Mitigated by the consumer-CI truth tests
  against real serialized values; a declaration without a test is incomplete.
- **Closed-by-default friction for additive evolution.** Explicit
  `additionalProperties: true` is available per model; the default protects
  response truth.
- **Wrapper verbosity.** Concrete per-instantiation models are explicit and
  readable; a future generic-schema mechanism can build on the same
  reference graph without changing emitted formats.
- **MCP client variability.** `outputSchema` is a standard tool field; older
  stdio clients ignore it, and the HTTP surface already returns
  `structuredContent`. The schema is self-contained via `$defs`.
- **Very large schemas in `mcp.json`.** `$defs` embed the transitive closure
  once per tool; for the first consumers this is small. A shared top-level
  definitions section is a possible later optimization, not a v1 need.
- **No runtime enforcement.** By design: dispatch stays consumer-owned and
  the schema is a contract, not a middleware. Runtime validation would be a
  separate, separately gated capability.

## Out of scope

- Implementation of model loading, validation, emitters or truth tests (the
  implementation tasks in `tasks.md`).
- Any consumer repin, release, publication, deployment or live service
  change.
- OpenAPI emission, generic type parameters, `oneOf`/`anyOf` schemas,
  request-body schemas or runtime validation.
