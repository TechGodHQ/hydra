# Consumer and literal compatibility inventory

Read-only inventory prepared for HYDRA-31. Every row names the exact commit that
was inspected in this run and the dependency declarations actually found there.
A repository that is inaccessible or unverified is listed as `UNVERIFIED`; it is
never inferred to be compatible.

Scope: every repository in the canonical `projects.yaml` (Hydra project
`ad94ea85-a075-5e1b-ba92-19f71fe97b4d`), including both GlotCap repositories,
plus Hydra's own examples. Inspection was performed against each repository's
committed `origin/main` tree (fetched on 2026-12-16/17 UTC) unless a row states
otherwise.

## Source-breaking model changes by release

These are the only Rust API additions that force consumer source edits. All new
serde fields are `#[serde(default)]`, so existing YAML definitions continue to
load unchanged; Rust struct literals do not.

| Release | `Operation` | `GenerateConfig` | `GeneratedArtifacts` / `Surface` |
| --- | --- | --- | --- |
| v0.3.0 | `+cli_output_flags`, `+http_error_responses` | `+ts_client_name` | `+ts_client_ts`; `+Surface::TsClient` |
| v0.4.0 | `+raw_response`, `+raw_response_content_type` | `+http_raw_response_dispatch_fn` (`impl Default` already existed) | unchanged |

Consequences for a prospective repin to `v0.4.0`:

- `Operation` literals must add the two raw-response fields. No canonical
  consumer constructs `Operation` in Rust; every consumer we can inspect loads
  its definition from `api/operations.yaml`, so this affects only in-repo Hydra
  tests/fixtures.
- `GenerateConfig` literals must add `http_raw_response_dispatch_fn`. Consumers
  that deserialize `hydra.yaml` or call `GenerateConfig::default()` need no
  source edit, but still must regenerate artifacts after repinning.
- Consumers that reject unknown YAML keys must extend their allowlist only if
  they want to *set* the new knob; omitting the key is valid and keeps the
  default.
- A repin is separately authorized work in each consumer repository. This
  inventory authorizes no repin, regeneration, publication or deployment.

## Unreleased: opt-in generated `describe` surface (HYDRA-41)

`GenerateConfig` gains one defaulted field, `describe`, with two optional
surfaces. Both are off by default; with neither set, the existing four artifacts
(`cli.rs`, `http.rs`, `mcp.json`, `ts-client/index.ts`) stay byte-identical and
no `contract.json` is written or checked. `GeneratedArtifacts` gains
`contract_json: Option<String>`, populated only when a surface is enabled.
Rust struct literals of `GenerateConfig` must add `describe` (or
`..Default::default()`); YAML loaders need no change.

- `describe.cli: true` generates a `Describe` variant, `DescribeArgs`, and a
  `GeneratedCommand::describe(&self) -> Option<i32>` helper into `cli.rs`. The
  contract is compiled into the binary through `include_str!("contract.json")`.
  A consumer CLI must call that helper before its normal dispatch and exit with
  the returned code; otherwise the variant falls through to the ordinary
  operation path. `describe` prints readable text, `describe --json` prints the
  document, and `describe OPERATION` prints one operation or exits non-zero with
  stderr only.
- `describe.http_path: "/contract"` generates a read-only GET route at that
  exact static path inside the generated router, so the consumer's existing
  auth layer covers it. The handler returns the same `generated/contract.json`
  bytes with `application/json`.
- Enabling either surface writes and checks `generated/contract.json`, a stable
  document with one object per operation (sorted by operation name; parameters
  sorted by name) carrying name, description, method, path, read, output_type,
  declared parameters and locations, declared schema subtrees, delivery,
  surfaces (the declared allowlist, or the effective generated surfaces when
  none is declared), cli_command, and declared HTTP error responses.
- Validation rejects a `describe` CLI command-name collision, a route-path
  collision with any generated HTTP operation, a non-`/` or placeholder-bearing
  `http_path`, and unknown `describe` config keys.

This is an opt-in generator capability, not a consumer repin, release,
publication or deployment. Consumers that do not set the new field need no
source or artifact change.

## Unreleased: undeclared inputs are rejected (HYDRA-42)

This behavior change is **on by default**; there is no configuration knob to
disable it. It applies to regenerated artifacts and therefore reaches a
consumer only when that consumer repins Hydra and regenerates. Consumers still
pinned to an older tag keep their current generated code and behavior.

- Generated HTTP handlers reject an undeclared query key and an undeclared
  top-level JSON body key before calling the consumer dispatch function. The
  response is `400` with one JSON object shape for both locations:
  `{"error":"undeclared input","operation":"<op>","location":"query"|"body","key":"<key>","declared":["<declared names>"]}`.
  This covers unary, raw-request and raw-response handlers, and operations that
  declare no query parameters now reject any query key. Nested body values are
  unchanged — the check is top-level only, as declared.
- Both MCP runtimes (`hydra-mcp-http`, `hydra-mcp-stdio`) reject a tool
  argument that is not in the tool's `inputSchema` properties when that schema
  sets `additionalProperties: false`. The call fails with JSON-RPC `-32602`
  whose message names the tool, the undeclared argument and the declared
  names; the consumer dispatch is not called. Tools whose schema does not set
  `additionalProperties: false` are unchanged.
- Generated `http.rs` now also exposes `GeneratedInputNames`,
  `GENERATED_INPUT_NAMES`, `declared_input_names`, `reject_undeclared_query`
  and `reject_undeclared_body`. Handwritten handlers for streaming operations
  (SSE routes are bound by hand) must call the same helper if they want the
  identical check; `examples/notes` does so for `subscribe_events`.
- Compatibility: callers that send only declared inputs — including an omitted
  optional input — behave exactly as before. Callers that today send misspelled
  or invented query keys, top-level body keys or MCP tool arguments will start
  receiving errors instead of silent success. Each consumer repository must
  audit its own callers before taking a release that contains this change; the
  ticket records that Rite, Litany, GitSpin and Docket callers were not
  checked here, and the comms email digest query string was unconfirmed.
- This adds no Cargo model or configuration field, so there is no struct-literal
  source edit. The only source-visible additions are the generated helper
  items above. Repin, regeneration, publication and deployment remain separately
  authorized in each repository.

## Unreleased: declared operation response schemas (HYDRA-46)

`ApiDefinition` gains a serde-defaulted `models: BTreeMap<String, ModelSchema>`
and `Operation` gains a serde-defaulted `output_schema: Option<String>`. Both
are omitted from serialization when absent, so every existing YAML definition
continues to load and regenerate byte-identically. Rust struct literals must
add `models: BTreeMap::new()` / `output_schema: None` (or use
`..Default::default()` for `Operation` where applicable). No canonical consumer
constructs these literals in Rust at the inspected commits.

- An operation may declare `output_schema: <Model>`, naming exactly one
  declared model. `output_type` remains a free-text label and is never parsed
  into a schema.
- Supported model subset: `type` (single or array including `null`),
  `properties`, `required`, `items`, boolean `additionalProperties`, `enum`,
  `$ref` exactly `#/models/<Name>`, `description`, `format` (`uuid`,
  `date-time`, `uri`), `minimum`/`maximum`, and `{}`. Unsupported keywords,
  external refs, undeclared refs, tuple items, invalid model names and
  generated-identifier collisions fail generation with named diagnostics.
- Objects are emitted closed (`additionalProperties: false`) unless explicitly
  opened. Optional and nullable remain distinct.
- Projections: `contract.json` gains a sorted `models` object and per-operation
  `output_schema` (both omitted when nothing is declared); unary MCP tools gain
  a self-contained draft 2020-12 `outputSchema` with sorted `$defs` and
  `#/$defs/` refs (undeclared tools and SSE are unchanged); the TypeScript
  client emits named interfaces/aliases for reachable declared models and keeps
  opaque aliases for undeclared output types, plus an `<Operation>Event` alias
  for a declared SSE payload.
- Adoption obligation: a consumer that declares `output_schema` must add a CI
  truth test that validates a real serialized response value against the
  emitted schema and fails on an undeclared extra field (closed object), a
  missing required field, a wrong type or enum value, a nullability mismatch,
  or an optional field serialized as `null`. A declaration without that test is
  incomplete adoption.
- Migration is opt-in per operation. Consumers pinned to an older tag keep
  their generated code and behavior. No release, tag, publication, deployment
  or consumer repin is authorized by this change.

## Unreleased: opt-in generated request context (HYDRA-47)

`GenerateConfig` gains one optional, serde-defaulted field,
`request_context`, disabled by default. With no table, every existing
artifact (`cli.rs`, `http.rs`, `mcp.json`, `ts-client/index.ts`, and
`contract.json` where `describe` is enabled) regenerates byte-identically.
Rust struct literals of `GenerateConfig` must add `request_context: None` (or
`..Default::default()`); YAML loaders need no change.

- The table declares the opt-in scope (`scope: operations` with an explicit
  `operations: [...]` list — the default — or `scope: project` for every
  unary, non-SSE, non-raw-response HTTP operation), the consumer-owned
  context type path (`context_type`), a request-parts extractor symbol
  (`extractor`), and a typed rejection mapper symbol (`rejection_mapper`).
- Opted-in generated handlers extract a `GeneratedRequestContext` before the
  body-consuming extractor. The extractor receives only
  `&axum::http::request::Parts` — never shared application state, the request
  body or a tool manifest — so no principal or identity can be deserialized
  from public JSON or inferred from operation names, paths or hints. axum
  runs the extractor before `Json`/raw bytes; a rejection returns the
  consumer-mapped response without calling dispatch or any provider work.
- The declared dispatch functions gain one separate typed argument,
  `Option<&ContextType>`: `Some(&context)` for opted-in operations and `None`
  for every other operation on the same router. `http_raw_dispatch_fn`
  follows the same shape when the seam is enabled. A consumer enabling the
  seam must update those dispatch signatures; `examples/notes` shows the
  shape.
- Validation rejects an empty or duplicate operation set, an unknown
  operation name, an operation that does not generate HTTP, an SSE operation,
  a `raw_response` operation, a project scope with no eligible operation, and
  unknown `request_context` keys. SSE, raw-response, CLI and MCP surfaces are
  unchanged.

This is an opt-in generator capability, not a consumer repin, release,
publication or deployment. Consumers that do not set the new field need no
source or artifact change.

## Direct Cargo consumers (git tag pin)

### Iris

- Exact commit inspected: `41b8f1e8df4f7f093d5d1e1f39c0b22282cda93d` (2026-12-16).
- Declaration: `crates/iris-codegen/Cargo.toml:13-14` —
  `hydra-core = { git = "https://github.com/TechGodHQ/hydra.git", tag = "v0.3.0" }`,
  same for `hydra-codegen`. `Cargo.lock:746-760` resolves both to
  `git+https://github.com/TechGodHQ/hydra.git?tag=v0.3.0#4b518b76ea9f731d75ae3e53f536f669dd493791`.
- `GenerateConfig` literal: `crates/iris-codegen/src/lib.rs:24-31` supplies
  `http_dispatch_fn`, `http_state_type`, `sse_binding_prefix`,
  `http_raw_dispatch_fn`, `generator_name`, `ts_client_name`.
  For `v0.4.0` it must add `http_raw_response_dispatch_fn`.
- `Operation` literals: none in `*.rs` (definitions come from
  `api/operations.yaml`).
- Generated artifacts: four committed surfaces (`generated/cli.rs`, `http.rs`,
  `mcp.json`, `ts-client/index.ts`); `crates/iris-codegen/tests/freshness.rs`
  asserts byte-identical regeneration including `ts_client_ts`.
- Compile evidence: the committed `v0.3.0` pin is what Iris builds today; a
  prospective `v0.4.0` compile was **not executed** in this run.

### Rite

- Exact commit inspected: `485ba415595e7f69101013bbd153319fcd15a5aa` (2026-11-09).
- Declaration: `crates/rite-codegen/Cargo.toml:13-14` pins `hydra-core` and
  `hydra-codegen` to `tag = "v0.2.2"`; `Cargo.lock:537-551` resolves to
  `?tag=v0.2.2#afd8303da577898db06212d87e0fd1d4a32a4d3b`.
- `GenerateConfig` literal: `crates/rite-codegen/src/main.rs:14-20` supplies five
  fields and omits `ts_client_name` (added in `v0.3.0`) and
  `http_raw_response_dispatch_fn` (added in `v0.4.0`).
- `Operation` literals: none in `*.rs`.
- Prospective `v0.4.0`: two literal fields must be added (or the literal replaced
  by `GenerateConfig::default()` plus overrides), then all four artifacts
  regenerated. This is the largest source gap in the fleet.
- Compile evidence: committed `v0.2.2` pin only; prospective compile **not
  executed**.

### Litany

- Exact commit inspected: `dfad502af0dd15bd02f8ac0168d1dbe81c496c43` (2026-12-14).
- Declarations: `crates/litany-codegen/Cargo.toml:10-11` pins `hydra-codegen` and
  `hydra-core` to `v0.3.0`; `crates/litany-server/Cargo.toml:13` pins
  `hydra-mcp-stdio` to `v0.3.0` and `:25` adds `hydra-codegen` as a
  build-dependency at `v0.3.0`; `Cargo.lock:415-440` resolves all three to
  `#4b518b76…`.
- No `GenerateConfig` literal: `crates/litany-codegen/src/main.rs` deserializes
  `hydra.yaml` (`http_dispatch_fn`, `http_state_type`, `ts_client_name`) into
  `GenerateConfig`, so serde defaults apply. Its `reject_unknown_config_keys`
  allowlist would reject `http_raw_response_dispatch_fn` until the list is
  extended; omitting the key is valid today.
- `Operation` literals: none in `*.rs`.
- Generated artifacts: four committed surfaces under `generated/`.
- Compile evidence: committed `v0.3.0` pin only; prospective compile **not
  executed**.

### GitSpin

- Exact commit inspected: `533855733b96aeae030956f6c0627f855e8dda75` (2026-11-30).
- Declaration: workspace `Cargo.toml:21-22` pins `hydra-core`/`hydra-codegen` to
  `tag = "v0.3.0"`; `Cargo.lock:459-473` resolves to `#4b518b76…`.
- Config: `crates/gitspin-cli/hydra.yaml` parsed with serde (three keys); a
  `GenerateConfig::default()` fallback exists at
  `crates/gitspin-codegen/src/main.rs:43`. No struct literals.
- `Operation` literals: none in `*.rs`.
- Generated artifacts: four committed surfaces under `crates/gitspin-cli/generated/`.
- Prospective `v0.4.0`: source-compatible for config handling (serde default /
  `Default` impl); regeneration required after repin. Compile **not executed**.

### Docket

- Exact commit inspected: `43fb2dce6cb95ca6d8f2da053a9d12ff01e701fc` (2026-12-13).
- Declaration: workspace `Cargo.toml:21-22` pins both crates to `v0.3.0`;
  `Cargo.lock:381-395` resolves to `#4b518b76…`.
- Config: `crates/docket-cli/hydra.yaml` parsed with serde (three keys);
  `GenerateConfig::default()` fallback at `crates/docket-codegen/src/main.rs:43`.
  No struct literals.
- `Operation` literals: none in `*.rs`.
- Generated artifacts: four committed surfaces under `crates/docket-cli/generated/`.
- Prospective `v0.4.0`: source-compatible for config handling; regeneration
  required after repin. Compile **not executed**.

## Generated-artifact consumer without a Cargo dependency

### GlotCap core

- Exact commit inspected: `682b4b9d32564ed1ff1d0a2acad451aef1c01845` (2026-10-04).
- No Hydra Cargo dependency in `Cargo.toml` or `Cargo.lock`. Committed Hydra
  projections exist at `api/operations.yaml`, `hydra.yaml` and
  `generated/{cli.rs,http.rs,mcp.json,ts-client/index.ts}`; the README states
  they are not compiled into or connected to the core.
- Generator pin: `.github/workflows/core-ci.yml` checks out
  `TechGodHQ/hydra` at ref `303ba7af54b2c54752c59c1e3a60828290f79e75` (a commit
  contained in the `v0.4.0` release target), builds `hydra-codegen` and runs
  `hydra-codegen check`.
- `Operation`/`GenerateConfig` literals: none in the compiled crates.
- Prospective `v0.4.0`: the committed artifacts should remain byte-identical
  because this definition declares no raw-response operations; that check was
  **not executed** against the released tag in this run. Any CLI integration is
  separately ticketed, not merged.

## Non-consumers (no Hydra dependency at the inspected commit)

- Creed — `04904407f3a76ffc2e0f4bc776ffb9d726484cf8` (2026-12-16); Go, `go.mod`
  only. No Hydra dependency or import.
- AnkiMCP — `1817ee5a8e93d852dcd3b1d9f2266862e856cf71` (2026-10-03); Python,
  `pyproject.toml` only. The v2 OpenSpec mentions Hydra as a future build-time
  projection, but that is specification text, not a dependency, and the work
  remains separately gated.
- GlotCap web — `b0635e19a74722eb4763349c7d47c868aa97d377` (2026-12-16);
  TypeScript/Convex `package.json` plus a Go `cli/go.mod`. No Hydra dependency;
  the "hydrate" matches are unrelated React state.
- Alice Board — `af128963e008905c8135576f63f29f44228ad95b` (2026-12-14, local
  remote-tracking ref from the last successful fetch). The current fetch failed
  without credentials, so the tip is **UNVERIFIED for freshness**; the inspected
  tree contains no `Cargo.toml` or `package.json`. `app/data/litany.py` consumes
  Litany's Hydra-*generated HTTP API* at runtime, which is an indirect product
  dependency, not a Hydra code dependency.
- Iris Clients — `c5b5ee4ebb78b792ae05caa38789e8fb1c1639e6` (2026-10-19); Expo
  TypeScript. Depends on `@techgod/iris-client@0.4.0` (the Iris-generated SDK),
  not on Hydra directly. The package-lock "hydrated" matches are Radix UI.
- PostGhost — `fb094eb651d1bc409ef983f97c96713f850b9876` (2026-08-03); Rust
  Axum/Clap workspace with no Hydra dependency or generated artifacts yet.

## Hydra internal consumers

`examples/notes`, `examples/security-scan` (workspace members) and
`examples/ts-client` (npm fixture) are maintained inside this repository; their
`api/operations.yaml` and generated artifacts are compiled and freshness-checked
by Hydra's own gates at every implemented head. The raw-response compile fixture
at `crates/hydra-codegen/tests/fixtures/raw-http-response/` exercises the new
`v0.4.0` fields in-tree. These are not external consumer obligations.

## Unverified rows

The following repositories are named in canonical `projects.yaml` under the
Infra project but are not present under `/opt/data/repos` for this runner, so no
manifest or commit was inspected. They are doctrine/configuration repositories,
but access is a fact that is recorded rather than assumed:

- `infra` — UNVERIFIED (source not accessible to this runner).
- `runner-context` — UNVERIFIED (source not accessible to this runner).
- `mono6f` — UNVERIFIED (source not accessible to this runner).
- `hermes-scripts` — UNVERIFIED (source not accessible to this runner).
- `hermes-skills` — UNVERIFIED (source not accessible to this runner).
- `feature-flags` — UNVERIFIED (source not accessible to this runner).

## Compile evidence statement

No consumer repository was compiled against a prospective `v0.4.0` pin in this
run. The exact revisions above are the consumers' current committed `main` tips
and the lockfile pins they build today. Rows describing what a prospective repin
would require are static findings from the inspected literals and serde
attributes, explicitly marked `not executed` where a compile would be needed to
call them green.
