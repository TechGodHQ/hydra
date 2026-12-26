# Operation response schemas specification

## ADDED Requirements

### Requirement: Response shapes are declared, never inferred

A definition MAY declare a top-level `models` mapping from model name to a
JSON Schema value, and an operation MAY reference exactly one declared model
with `output_schema`. Hydra SHALL NOT infer a response schema from
`output_type`, Rust types, operation names, paths, examples or generated
artifacts. `output_type` SHALL remain free-text documentation.

#### Scenario: an operation names a declared model

- **WHEN** an operation declares `output_schema: ThreadList` and the
  definition declares a `ThreadList` model
- **THEN** generation SHALL use that model for every schema-aware surface
  of the operation
- **AND** it SHALL NOT derive the schema from the operation's
  `output_type: Vec<Thread>` text.

#### Scenario: a project that declares nothing is unchanged

- **WHEN** a definition declares no `models` and no operation declares
  `output_schema`
- **THEN** regeneration SHALL produce byte-identical `cli.rs`, `http.rs`,
  `mcp.json`, `ts-client/index.ts` and, where generated, `contract.json`
- **AND** `hydra check` SHALL pass without artifact changes.

### Requirement: the declared schema vocabulary covers real response shapes

Hydra SHALL validate and emit a declared JSON Schema subset containing
`type` (single or an array including "null"), `properties`, `required`,
`items`, boolean `additionalProperties`, `enum`, `$ref` pointing to
`#/models/<Name>`, `description`, `format` as annotation, `minimum`,
`maximum`, and the empty schema `{}`. It SHALL express lists, wrapper
compositions, optional fields, nullable fields, free-form values, SSE event
payloads and no-output operations without inference.

#### Scenario: optional and nullable fields remain distinguishable

- **WHEN** a model declares a field in `required` with a `type` array
  containing "null" and another field absent from `required`
- **THEN** the projected TypeScript type SHALL be required-and-nullable for
  the first and optional for the second
- **AND** the emitted JSON Schema SHALL preserve the same distinction.

#### Scenario: a wrapper is composed from named models

- **WHEN** an operation returning `RetainedPage<Thread>` declares
  `output_schema: RetainedPageThread` and that model `$ref`-s `Thread`,
  `SnapshotMetadata` and `CoverageSummary`
- **THEN** every projection SHALL resolve the composition from those declared
  models
- **AND** Hydra SHALL NOT instantiate a generic type or infer item types.

#### Scenario: SSE payloads and no-output operations are covered

- **WHEN** an SSE operation declares a payload `output_schema`
- **THEN** the schema SHALL appear in `contract.json` and as a TypeScript
  payload alias without changing `SseFrame` stream behavior, and it SHALL NOT
  appear in MCP
- **WHEN** an operation declares neither an output nor `output_schema`
- **THEN** it SHALL keep today's void behavior with no schema artifacts.

#### Scenario: free-form data is declared as such

- **WHEN** a response field is a free-form JSON value
- **THEN** the model SHALL declare it as `{}` or an object with
  `additionalProperties: true`
- **AND** an object schema that does not explicitly set
  `additionalProperties: true` SHALL be emitted as
  `additionalProperties: false`.

### Requirement: generation rejects invalid declarations

Generation SHALL fail closed, naming the model and location, when a model
name is not a valid identifier, a model reuses a generated identifier, an
`output_schema` names no declared model, a `$ref` points outside
`#/models/<Name>` or at an undeclared model, an unsupported keyword or type
appears, or `output_schema` is declared on a `raw_request` or `raw_response`
operation.

#### Scenario: unknown model reference is rejected

- **WHEN** an operation declares `output_schema: MissingModel` and no such
  model exists
- **THEN** generation SHALL fail with a diagnostic naming the operation and
  `MissingModel`
- **AND** it SHALL write no artifacts.

#### Scenario: unsupported schema keyword is rejected

- **WHEN** a model contains `oneOf`, `anyOf`, `allOf`, `not`,
  `patternProperties`, `$id`, an external `$ref` or another keyword outside
  the declared subset
- **THEN** generation SHALL fail with a named diagnostic rather than emit a
  partially understood schema.

#### Scenario: identifier collision is rejected

- **WHEN** a model name collides with `JsonValue`, `ClientOptions`,
  `ApiError`, the configured client class name, `SseFrame` or `SseStream`
  when the definition contains an SSE operation, or a generated
  `<Operation>Params`, `<Operation>Result` or `<Operation>Event` identifier
- **THEN** generation SHALL fail before writing a TypeScript client that
  would not compile.

### Requirement: contract.json reports declared models and references

When describe surfaces are enabled and at least one model is declared, the
generated contract SHALL contain a `models` object sorted by model name and
each declaring operation SHALL carry an `output_schema` key naming its model.
When no model is declared, both SHALL be omitted so existing contract bytes
are unchanged.

#### Scenario: contract exposes models for consumers

- **WHEN** a definition with an enabled describe surface declares
  `Thread`, `ThreadList` and a `list_threads` operation using `ThreadList`
- **THEN** `contract.json` SHALL contain both models in stable order and the
  operation's `output_schema: "ThreadList"`
- **AND** `$ref` values SHALL remain resolvable inside the contract document.

### Requirement: unary MCP tools expose a self-contained outputSchema

Each generated unary MCP tool whose operation declares `output_schema` SHALL
carry an `outputSchema` that embeds the transitive closure of referenced
models under `$defs` with references rewritten to `#/$defs/<Name>`. Tools
without a declaration SHALL remain byte-identical, and SSE operations SHALL
remain excluded from MCP.

#### Scenario: a tool declares its structured result

- **WHEN** the `list_threads_v2` tool is generated from an operation whose
  `output_schema` is `RetainedPageThread`
- **THEN** the tool SHALL contain a draft 2020-12 `outputSchema` whose
  `$defs` include `RetainedPageThread`, `Thread`, `Contact`,
  `SnapshotMetadata`, `CoverageStatus`, `AttachmentContentStatus` and
  `CoverageSummary` in stable order
- **AND** `hydra-mcp-http`'s existing `structuredContent` response SHALL be
  describable by that schema without a runtime change.

#### Scenario: undeclared tools do not change

- **WHEN** a unary tool's operation declares no `output_schema`
- **THEN** its emitted tool object SHALL contain no `outputSchema` key
- **AND** its bytes SHALL match the pre-change output.

### Requirement: the TypeScript client emits named model types

For declared models reachable from TypeScript-client operations, the
generated client SHALL emit deterministic named TypeScript declarations
replacing opaque records: object interfaces, array aliases, enum unions and
primitive aliases, with `| null` for nullable fields, `?` for optional
fields and `JsonValue` for free-form values. Output names with no declared
model SHALL keep today's opaque aliases. SSE operations SHALL keep
uninterpreted `SseFrame` streams and gain only a payload alias.

#### Scenario: Thread renders as a real interface

- **WHEN** the `Thread` model is declared as above
- **THEN** the generated client SHALL emit a `Thread` interface with
  `provider_instance?: string`, `title: string | null`,
  `participants: Contact[]` and `metadata: JsonValue`
- **AND** `list_threads` SHALL return `ThreadList` rather than
  `Array<Record<string, unknown>>`.

#### Scenario: SSE framing is not reinterpreted

- **WHEN** an SSE operation declares a payload schema
- **THEN** its method SHALL still return `AsyncIterable<SseFrame>`
- **AND** the schema SHALL be exposed only as `contract.json` data and a
  named payload type alias.

### Requirement: consumers keep declared schemas true in CI

An operation that declares `output_schema` SHALL be considered adopted only
when its consumer validates at least one real serialized response value
against the emitted schema in CI. The check SHALL fail on an undeclared extra
field for closed objects, a missing required field, a wrong type or enum
value, or a nullability mismatch, and SHALL NOT validate a hand-written
literal that bypasses the response serializer.

#### Scenario: drift fails the consumer gate

- **WHEN** a producer adds a field to a closed response model without
  updating the declared schema
- **THEN** the consumer's truth test SHALL fail against the schema
- **AND** the adoption SHALL not be reported complete.

#### Scenario: matching serialization passes

- **WHEN** the real domain value is serialized through the operation's
  normal serializer and matches the declared schema
- **THEN** the truth test SHALL pass and the operation SHALL be considered
  schema-verified.

### Requirement: response-schema evolution has a declared compatibility policy

Object schemas SHALL be closed by default and open only by explicit
`additionalProperties: true`. Adding a field that is not declared SHALL be
treated as invalid drift. Declaring an optional field SHALL be a
non-breaking additive change when consumers regenerate before the producer
serves it; declaring a required field, removing or renaming a field, changing
a type or nullability, or narrowing an enum SHALL be breaking.

#### Scenario: additive field requires a declaration

- **WHEN** a closed model gains a new field in real responses without a
  matching schema declaration
- **THEN** the change SHALL be classified and rejected as drift, not as a
  compatible addition
- **WHEN** the field is declared optional and consumers regenerate first
- **THEN** the change SHALL be classified as non-breaking.

#### Scenario: open models evolve additively

- **WHEN** a model declares `additionalProperties: true` and a response adds
  an optional field
- **THEN** no schema change SHALL be required for that addition
- **AND** adding a required field SHALL still be breaking.

### Requirement: migration is opt-in per operation

A project SHALL be able to adopt one operation at a time: declare models,
declare `output_schema` on that operation, regenerate, and add its truth
test, while every undeclared operation and every project that declares
nothing regenerates byte-identically. No consumer repin, release or
deployment SHALL be implied by this capability.

#### Scenario: partial adoption stays bounded

- **WHEN** one operation declares a schema and the rest of the definition
  declares none
- **THEN** artifacts SHALL change only where that declaration or a shared
  declared model name requires it
- **AND** `hydra check` SHALL still verify the full committed output.

#### Scenario: adoption waits for an authorized release

- **WHEN** a consumer wants the capability
- **THEN** it SHALL wait for a released Hydra version containing it and its
  own authorized repin ticket
- **AND** this proposal alone SHALL NOT change any consumer repository.
