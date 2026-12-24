# Declare operation response schemas

## Why

Hydra's operation definition carries `output_type` as free text: a Rust-ish
label such as `Vec(Thread)`, `RetainedPage(Thread)`, `Value` or `()`. Nothing
checks that the named type exists, and no surface can report a response's
fields from the definition alone:

- `generated/contract.json` records `output_type` as a string and infers no
  schema (HYDRA-41).
- `generated/mcp.json` tools have no `outputSchema`, even though the
  `2026-07-28` MCP HTTP runtime already returns `structuredContent`.
- The TypeScript client turns every named output type into
  `Record<string, unknown>` and `RetainedPage<T>` results into `unknown`.

Consumers therefore learn response shapes by reading handlers or source
(Iris's `Thread` and `RetainedPage<Thread>` are the first case), and a
hand-written schema that drifts from the real response would be worse than
none. IRIS-103 cannot be finished without a declared answer.

## What changes

- Add an optional top-level `models:` map to `api/operations.yaml`: named
  JSON Schema values that describe response bodies, with `$ref:
  "#/models/<Name>"` for composition.
- Add an optional per-operation `output_schema:` that names exactly one
  declared model. Absence preserves today's behavior for that operation.
- Project the declarations onto every schema-aware surface:
  - `generated/contract.json` gains a sorted `models` table and a per-operation
    `output_schema` reference;
  - generated unary MCP tools gain a self-contained `outputSchema`;
  - the generated TypeScript client emits named model types instead of opaque
    records, plus a payload alias for SSE operations.
- Define generation-time validation for the model map, references, supported
  JSON Schema subset and emitted-identifier collisions.
- Define the consumer-CI truth check that validates real serialized responses
  against the declared schema, and the compatibility policy for response
  changes (including extra fields).
- Define migration: opt-in per operation, and a project that declares no
  schemas regenerates with byte-identical artifacts.

## What does not change

- Hydra does not infer schemas from Rust types, operation names, paths or
  examples. `output_type` stays free-text documentation; `output_schema` is
  the declaration.
- No runtime response validation or dispatch change is added. HTTP handlers,
  CLI dispatch, MCP runtimes and consumer business logic keep their current
  boundaries; the truth check lives in consumer CI.
- No generator output changes for operations that declare nothing, and no
  consumer is repinned, released, published or deployed by this proposal.
- `hydra-mcp-stdio`'s `2024-11-05` protocol does not gain `outputSchema`
  semantics; the manifest field remains opaque to that runtime.

## Impact

- New OpenSpec change: `declare-operation-output-schemas`.
- Planned implementation areas: `hydra-core` model + validation,
  `hydra-codegen` contract/MCP/TypeScript emitters and validation, codegen
  and freshness tests, `examples/notes` and `examples/ts-client` truth-check
  demonstrations, README and `docs/consumer-compatibility.md`.
- This PR contains specification artifacts only. Implementation, consumer
  adoption, any release and any consumer repin are separately gated.
