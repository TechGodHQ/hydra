# hydra

One API definition, many surfaces. Hydra projects a single, explicit
`api/operations.yaml` onto four committed surfaces — CLI (clap), HTTP
(axum), MCP (tool schemas + stdio runtime), and a fetch-based TypeScript
client — so the same operation contract powers every interface without drift.

Extracted from [iris](https://github.com/TechGodHQ/iris)'s `iris-codegen`,
generalized for reuse across TechGodHQ Rust projects. Born from a spike that
evaluated (and rejected) macro-based inference layers; see iris's
`docs/spikes/server-less.md` for the rationale. Hydra's rule: **no name-based
inference — everything is declared**.

```
               api/operations.yaml          (single source of truth)
                        |
              cargo run -p hydra-codegen -- write
                        |
        +---------------+----------------+----------------------+
        |               |                |                      |
   generated/cli.rs  generated/http.rs  generated/mcp.json  generated/ts-client/index.ts
        |               |                |                      |
   clap structs     axum routes      tool schemas          fetch SDK
        |               |                |                      |
        +---------------+----------------+----------------------+
                        |
            your operation dispatch (one function)
```

## Crates

- `hydra-core` — the API definition model (operations, parameters,
  locations, surface allowlists) and validation. No generation, no I/O.
- `hydra-codegen` — the generator + `hydra` CLI (`write` / `check`).
  Per-project knobs live in `hydra.yaml`.
- `hydra-mcp-stdio` — a minimal reusable MCP stdio server (JSON-RPC 2.0,
  newline-delimited) you hand your generated tool schemas and one dispatch
  closure.
- `hydra-mcp-http` — a reusable, stateless MCP Streamable HTTP server for the
  `2026-07-28` profile, plus a JSON-only compatibility lane for clients that
  open with the legacy `initialize` handshake (`2025-11-25`, `2025-06-18`,
  `2025-03-26`). It validates explicit per-request metadata, mirrored
  method/name headers, and an explicit Origin policy, then calls one
  consumer-owned async dispatch closure.
- `examples/notes` — a complete four-surface project. Copy it as a template.
- `examples/ts-client` — a TypeScript-only Iris consumer fixture with
  `tsc --noEmit` coverage.

## Usage

1. Describe operations in `api/operations.yaml`:

```yaml
operations:
  - name: get_note
    description: Get a single note by ID.
    method: GET
    path: /notes/{note_id}
    read: true
    output_type: Note
    parameters:
      - name: note_id
        description: Note ID to fetch.
        type: string
        required: true
        location: path
```

2. Add a `hydra.yaml` pointing generated handlers at your dispatch and state:

```yaml
http_dispatch_fn: "crate::execute_operation_http"
http_state_type: "crate::AppState"
# Only needed if the definition has raw_request operations:
# http_raw_dispatch_fn: "crate::execute_operation_raw_http"
# Only needed if the definition has raw_response operations:
# http_raw_response_dispatch_fn: "crate::execute_operation_raw_response"
# Exported class name for the generated TypeScript client:
ts_client_name: "NotesClient"
```

3. Generate and commit:

```bash
cargo run -p hydra-codegen -- write   # writes generated/{cli.rs,http.rs,mcp.json,ts-client/index.ts}
cargo run -p hydra-codegen -- check   # CI guard: fails if artifacts are stale
```

4. `include!` the generated files, implement one dispatch function, and wire
   your binaries. See `examples/notes/src/lib.rs`.

### Stateless MCP Streamable HTTP

`hydra-mcp-http` is an embedded-host runtime, not a standalone service. The
host owns the listener and nests the returned router at an explicit path. The
reference Notes consumer mounts it at `/mcp`:

```bash
cargo run -p notes-example --bin notes-mcp-http
```

The Notes binary binds only to `127.0.0.1:8942` and prints the local endpoint.
A current-protocol client sends one JSON-RPC request per POST with:

- `Content-Type: application/json`;
- an `Accept` value explicitly containing both `application/json` and
  `text/event-stream`;
- `MCP-Protocol-Version: 2026-07-28`;
- `Mcp-Method` matching the JSON-RPC method; and
- `params._meta` containing
  `io.modelcontextprotocol/protocolVersion` and
  `io.modelcontextprotocol/clientCapabilities`.

`tools/call` additionally mirrors `params.name` through `Mcp-Name`. Names that
cannot be represented as a safe plain header use the MCP Base64 sentinel form
`=?base64?{value}?=`. At `2026-07-28`, `server/discover` and `tools/list`
results carry the required `ttlMs` and `cacheScope: "public"` caching hints.
The runtime validates the generated tool manifest at construction, preserves
its exact order and objects for `tools/list`, and rejects unsupported
`x-mcp-header` annotations rather than advertising a contract it cannot
validate.

A client that opens with the legacy `initialize` handshake (notably Claude's
connector setup) is served by the same router without per-request
`io.modelcontextprotocol/protocolVersion` metadata. A request is treated as
legacy-framed when its body has no such metadata and the
`MCP-Protocol-Version` header either names `2025-11-25`, `2025-06-18` or
`2025-03-26`, or is absent on `initialize`. Legacy answers are JSON-only
(`application/json`, never `text/event-stream`): `initialize` echoes a
supported requested version (falling back to `2025-11-25`) with the tools
capability and server identity, notifications return `202` with no body,
`ping` returns `{}`, and `tools/list`/`tools/call` work without the modern
metadata or the `Mcp-Method`/`Mcp-Name` mirrors. `structuredContent` is
included only for object results, because older clients reject arrays there;
the text block always carries the value. No session id is created.

The default `OriginPolicy::RejectPresented` permits non-browser clients that
omit `Origin` and rejects every presented Origin. Hosts that deliberately need
browser-origin validation must provide a finite `OriginPolicy::AllowExact`
list and own any separately reviewed CORS or Private Network Access layer.
This runtime emits no CORS/PNA headers, handles no `OPTIONS` preflights, does
not create sessions or `Mcp-Session-Id` headers, and has no GET stream. Its
legacy `initialize` lane is compatibility only: it answers over
`application/json`, never adds `text/event-stream` responses, and does not
implement the older HTTP+SSE transport. It also never binds a listener,
chooses a mount path, or implements consumer operation semantics.

The reproducible reference checks are:

```bash
cargo test --locked -p hydra-mcp-http
cargo test --locked -p notes-example --test mcp_http -- --nocapture
```

The second command starts an isolated ephemeral loopback listener and drives it
with an independent HTTP client fixture. It prints the actual synthetic
`server/discover` → `tools/list` → `tools/call` responses, then the rejected
Origin/name/undeclared-tool responses and a fixture-state before/after check;
this is real TCP traffic, not a `Router::oneshot`-only transcript. It requires
no manually running service or credentials.

For the standalone reference host, start it with
`cargo run --locked -p notes-example --bin notes-mcp-http`. It binds only to
`127.0.0.1:8942`; stop that sample process with Ctrl-C. The example host owns
the listener lifecycle; the generic router has no listener or MCP session to
shut down. Embedding applications must wire their own process signal and
listener shutdown policy. The transport does not implement protocol-level
DELETE session termination.

A consumer dispatch error is returned as client-visible tool text. Consumer
implementations are responsible for returning only safe, value-free public
messages; do not forward secrets, raw request/configuration data, or internal
error details.

### JSON batch operations

Hydra v0.2.0 can project a declared `json` body parameter to HTTP, MCP, and
CLI. Declare the JSON Schema explicitly; Hydra embeds it in the MCP input
schema and generates the HTTP route from the same operation. For a batch that
needs a shell-friendly CLI representation, declare the representation rather
than inferring one:

```yaml
- name: ingest_batch
  description: Apply an ordered, replayable source batch.
  method: POST
  path: /ingest/batches
  read: false
  output_type: IngestReceipt
  parameters:
    - name: replay_key
      description: Stable idempotency key.
      type: string
      required: true
      location: body
    - name: events
      description: Ordered source events.
      type: json
      required: true
      location: body
      schema:
        type: array
        minItems: 1
        items: { type: object }
      cli:
        flag: event
        multiple: true
```

HTTP and MCP callers pass `events` as the declared JSON array. The generated
CLI accepts repeated `--event '<json object>'` flags; the consumer's single
dispatch function parses that explicit CLI representation before typed
validation and persistence. Hydra does not own source-specific event models,
batch hashing, idempotency, or transactions. `examples/notes` contains a
tested `ingest_batch` reference operation and is the pattern Iris should use.

### Fetch-based TypeScript client

The fourth surface emits `generated/ts-client/index.ts`, a zero-runtime-
dependency SDK that uses the platform `fetch` API. It exports one typed
parameter interface and result alias per unary operation, plus a configured
client class:

```yaml
- name: list_threads
  description: List conversation threads.
  method: GET
  path: /threads
  read: true
  output_type: Vec<Thread>
  surfaces: [ts_client]
  parameters:
    - name: limit
      description: Maximum number of threads.
      type: u32
      required: false
      location: query
```

Parameter `location` is the complete request mapping: path values are
`encodeURIComponent`-escaped, query values are written only when present, and
body values are serialized as JSON using their declared wire keys. JSON
parameters are projected from their explicit JSON Schema (including optional
object fields, arrays, and unions), never from parameter names. `u32` and
other numeric definitions map to TypeScript `number`; this is intentionally
documented as an IEEE-754 precision boundary for `i64`-sized values.

Construct the generated client with `{ baseUrl, token?, fetch? }`. `token`,
when supplied, becomes a bearer `Authorization` header; `fetch` is injectable
for tests and non-browser runtimes. Non-2xx responses throw `ApiError` with
the status and parsed response body. An operation that declares
`output_schema` gets a named declaration from that model; every other named
output type stays an opaque `Record<string, unknown>` alias for the consumer
to refine. Unary operations with `surfaces: null` include the TypeScript
client; an explicit allowlist can select `[ts_client]` or exclude it.

An SSE operation opts into the TypeScript client only through an explicit
allowlist; with no allowlist, SSE stays on HTTP/CLI and out of the client:

```yaml
- name: subscribe_events
  description: Subscribe to a realtime event stream.
  method: GET
  path: /v1/events
  read: true
  delivery: sse
  surfaces: [http, ts_client]
```

The generated method returns `AsyncIterable<SseFrame>`, where
`SseFrame = { event: string; data: string; id?: string }` carries only
uninterpreted framing records — Hydra never infers event schemas from the
declared output type. An absent or empty event field becomes `"message"`;
data values are joined with one newline; `id` is present only when the frame
declared a valid (NUL-free) id. The method accepts an optional
`{ signal?: AbortSignal }` and supports `for await` / iterator `return()` for
prompt cancellation.

Framing is deliberately minimal and deterministic: incremental fatal UTF-8
decoding (one initial BOM ignored), LF/CRLF/bare-CR line delimiters with a
one-byte CR lookahead, `field: value` splitting at the first colon with at
most one leading space removed, comments and unknown fields ignored, and
frame-local event/data/id reset at every blank line. Each wire frame is
bounded at 1,048,576 incoming bytes including its terminating delimiter;
overflow raises `RangeError`, cancels the stream, and emits no record from
the offending frame. A successful response must carry a case-insensitive
`text/event-stream` MIME essence (parameters allowed) and a body; non-2xx
responses use the normal `ApiError` path before parsing. Natural EOF
finalizes decoding, resolves a pending CR, and never synthesizes a delimiter
or reconnects.

Limitations: this is not browser `EventSource` compatibility. There is no
reconnect, retry, replay, `Last-Event-ID` cursor, typed JSON/domain
inference, query-string token, new auth policy, or SSE inclusion in MCP or
`raw_request`; the contract is async-iterable based and requires a fetch
implementation with `ReadableStream` (Node 22+ or browsers).

Run the checked-in Iris consumer fixture with:

```bash
cd examples/ts-client
npm install
npm run generate
npm run check:generated
npm run typecheck
npm run test:sse
```

### Declared response schemas

An operation may declare its response shape against a top-level `models`
mapping. The declaration is explicit; `output_type` remains a free-text
label and is never parsed into a schema.

```yaml
models:
  ThreadStatus:
    type: string
    enum: [active, archived, deleted]
  Thread:
    type: object
    required: [id, title, status, metadata]
    properties:
      id: { type: string, format: uuid }
      provider_instance: { type: string }
      title: { type: [string, "null"] }
      status: { $ref: "#/models/ThreadStatus" }
      metadata: {}
  ThreadList:
    type: array
    items: { $ref: "#/models/Thread" }

operations:
  - name: list_threads
    description: List conversation threads.
    method: GET
    path: /threads
    read: true
    output_type: Vec<Thread>
    output_schema: ThreadList
    parameters: []
```

The supported draft 2020-12 subset is deliberately small: `type` (one name or
an array including `null`), `properties`, `required`, `items`,
`additionalProperties` (boolean), `enum` (non-empty JSON scalars),
`$ref` exactly `#/models/<Name>`, `description`, `format` (`uuid`,
`date-time`, `uri`; annotation only), `minimum`/`maximum` on numeric schemas,
and the empty schema `{}` for free-form values. `oneOf`, `anyOf`, `allOf`,
`not`, conditionals, pattern properties, tuple `items`, `$id`, external
refs, and every other keyword are rejected with a diagnostic naming the model
and JSON path.

Object schemas are **closed by default**: an object without an explicit
`additionalProperties` is emitted with `"additionalProperties": false`. Use
`additionalProperties: true` for an open object, or `{}` for an
unconstrained value. Optional and nullable are distinct: keep a nullable
field in `required` and include `"null"` in its `type`; omit an optional
field from `required` (and use `skip_serializing_if` in the producer so it is
absent, never null). `output_schema` is invalid on `raw_request` and
`raw_response` operations.

Projections:

- `generated/contract.json` gains a sorted top-level `models` object and a
  per-operation `output_schema` key when a `describe` surface is enabled.
  Both are omitted when nothing is declared, so existing contract bytes do
  not change.
- `generated/mcp.json` unary tools whose operation declares a schema gain a
  self-contained draft 2020-12 `outputSchema` with the transitive model
  closure under sorted `$defs` and references rewritten to `#/$defs/<Name>`.
  Undeclared tools are unchanged; SSE operations remain excluded from MCP.
- The TypeScript client emits deterministic named declarations — object
  interfaces, array aliases, enum unions, primitive aliases, `JsonValue` for
  `{}`, `?` for optional fields, `| null` for nullable fields — for models
  reachable from a client operation. Declared result aliases reference the
  model. Undeclared output types keep their opaque aliases; SSE operations
  keep `AsyncIterable<SseFrame>` and gain only a payload alias
  (`<Operation>Event`).

A declaration is only adopted when its consumer validates at least one real
serialized response value against the emitted schema in CI. The validator
must reject an undeclared extra field on a closed object, a missing required
field, a wrong type or enum value, a nullability mismatch, and an optional
field serialized as `null` when it is not nullable. Hydra's own reference
checks are `examples/notes/tests/truth.rs` (real `serde_json` serialization)
and `examples/ts-client/test/models.test.ts` (typed fixture against the
generated `outputSchema`).

Compatibility policy: closed objects reject undeclared fields as drift;
declaring an optional field is non-breaking when consumers regenerate before
the producer serves it; declaring a required field, removing or renaming a
field, tightening a type or nullability, or narrowing an enum is breaking.
Open objects accept additional optional fields but still treat a new required
field as breaking. Migration is opt-in per operation, and a project that
declares nothing regenerates byte-identically. No release, tag, publication,
deployment, or consumer repin is implied by this capability.

**Rust API compatibility:** `ApiDefinition` gains `models` and `Operation`
gains `output_schema`; both are `#[serde(default)]`, so existing YAML
definitions load unchanged. Rust struct literals must add
`models: BTreeMap::new()` and `output_schema: None`. Account for that public
API break when selecting a release version; do not hide it in a consumer
dependency repin.

### CLI-only boolean presentation flags

An operation can explicitly declare boolean presentation choices that belong
only to its generated CLI argument struct. They are not parameters: Hydra does
not add them to HTTP input, MCP input, or `GeneratedCommand::parameters_json()`.
The consumer reads the generated boolean and decides how to render its own
output.

```yaml
- name: list_records
  description: List records.
  method: GET
  path: /records
  read: true
  output_type: Vec<Record>
  parameters:
    - name: cursor
      description: Opaque page cursor.
      type: string
      required: false
      location: query
  cli_output_flags:
    - flag: include-cursor
      field: include_cursor
      description: Include the checkpoint beside each displayed record.
```

This emits `pub include_cursor: bool` with an explicit
`#[arg(long = "include-cursor", action = clap::ArgAction::SetTrue)]` attribute:
the field is `false` when omitted and `true` for `--include-cursor`; it does
not accept a value. `flag` is kebab-case without `--`, `field` is a Rust-safe
snake_case field, and both must be unique across parameter fields, effective
long flags, CLI companions, and clap's reserved `--help`. Output flags require
a CLI surface and are intentionally boolean-only in v1—no aliases, defaults,
types, inferred semantics, or runtime actions.

**Rust API compatibility:** adding `cli_output_flags` is source-breaking for
Rust callers that construct `Operation` with a struct literal. Existing YAML
definitions remain compatible through `#[serde(default)]`, but direct literals
must add `cli_output_flags: vec![]`. Account for that public API break when
selecting the release version; do not hide it in a consumer-only dependency
repin.

### Declared typed HTTP errors

An HTTP-generating operation can declare the fixed error responses that its
existing runtime binding may return. Hydra owns the wire representation; the
consumer still owns classification, authentication, and the decision to return
an error rather than continue its operation or open an SSE stream.

```yaml
- name: subscribe_events
  description: Stream normalized events.
  method: GET
  path: /events
  read: true
  output_type: Event
  parameters: []
  delivery: sse
  surfaces: [http]
  http_error_responses:
    - name: invalid_replay_cursor
      status: 400
      fields:
        - name: error
          type: string
          required: true
          const: invalid_replay_cursor
    - name: replay_cursor_expired
      status: 409
      fields:
        - name: error
          type: string
          required: true
          const: replay_cursor_expired
        - name: oldest_cursor
          type: string
          required: false
```

The generated HTTP artifact exposes a public
`subscribe_events_http_errors` module with typed constructors such as
`invalid_replay_cursor()` and
`replay_cursor_expired(oldest_cursor: Option<String>)`. Each returned public
response type implements Axum `IntoResponse`, emits the declared status and an
`application/json` object, and keeps its status/body state private. Constants
are declaration-owned and never constructor arguments; optional dynamic fields
are omitted rather than serialized as `null` when `None`.

V1 is intentionally closed: error names and field names are Rust-safe
`snake_case`; field names are the exact flat JSON keys; `type: string` is the
only supported field type; statuses must be 400 through 599; and `const` is a
non-empty string allowed only on required fields. Explicitly non-string values
(`null`, numbers, booleans, sequences, maps) and empty strings are rejected at
load time with the offending field path; omitting the `const` key leaves the
field dynamic. Hydra rejects unknown keys, duplicate names, invalid statuses,
generated-symbol collisions, and declarations on
operations without HTTP generation before code generation. The declaration
does not alter request inputs, CLI arguments, MCP schemas, unary route
dispatch, or the existing SSE binding hook.

**Rust API compatibility:** adding `http_error_responses` is source-breaking
for Rust callers that construct `Operation` with a struct literal. Existing
YAML definitions remain compatible through `#[serde(default)]`, but direct
literals must add `http_error_responses: vec![]`. Account for that public API
break when selecting a future release version; do not hide it in a consumer
dependency repin.

### Security-scanner consumer boundary

`examples/security-scan` is a deliberately small, fixture-backed consumer
reference. Its explicit `run_security_scan` operation projects to CLI, HTTP,
and MCP, while the consumer—not Hydra—owns a typed `SecurityScanner` trait and
the single dispatch function. The checked-in fixture only accepts
`fixture:demo-repo` and the optional `baseline` profile. It never treats input
as a command, filesystem path, or URL.

The fixture needs no configuration. A future live adapter must read only
`DEEPSEC_ENDPOINT` (an absolute HTTPS URL) and `DEEPSEC_TOKEN` (a non-empty
credential) from its environment. Neither belongs in source, generated output,
logs, requests, or public errors. Consumer adapters must map private failures
to the fixed public `invalid_request`, `scanner_unavailable`, or `scan_failed`
error codes without serializing vendor details, credentials, headers, endpoints,
or raw scanner output.

## Raw-request (webhook) operations

Operations that must see the exact wire representation — signature-verified
webhooks, for example — opt in with `raw_request: true`. The generated HTTP
handler receives the raw body bytes and a header map instead of typed
extraction, and dispatches to `http_raw_dispatch_fn`:

```yaml
- name: receive_webhook
  description: Receive a signed webhook payload.
  method: POST
  path: /hooks/github
  read: false
  output_type: Value
  parameters: []
  surfaces: [http]
  raw_request: true
```

Rules: `http` must be the only listed surface, the operation is unary (no
SSE), and body-location parameters are rejected — the raw bytes replace
JSON body extraction. The header map lowercases names, drops non-UTF-8
values, and collapses repeated headers to the last value. Definitions
without raw operations generate byte-identical output to before the flag
existed.

## Raw-response (finite binary output) operations

Operations that return one finite byte body can opt in with
`raw_response: true`. Unlike `raw_request`, this preserves the ordinary
explicit path/query/JSON-body input extraction and changes only the success
response representation:

```yaml
- name: fetch_blob
  description: Return the exact stored blob bytes.
  method: GET
  path: /blobs/{blob_id}
  read: true
  output_type: Vec<u8>
  surfaces: [http]
  raw_response: true
  raw_response_content_type: application/octet-stream
  parameters:
    - name: blob_id
      description: Blob identifier.
      type: string
      required: true
      location: path
```

The generated handler passes the operation name and existing
`GeneratedOperationInput` to the consumer's configured
`http_raw_response_dispatch_fn`, which asynchronously returns `Vec<u8>`.
The generated handler type-annotates its dispatch binding as `Vec<u8>`, so a
dispatcher returning any other type (for example `axum::body::Body`) fails to
compile. Hydra emits those bytes unchanged as one finite response with fixed
HTTP 200
and the declared `Content-Type`; it does not UTF-8 decode, JSON-serialize,
base64-wrap, stream, or select dynamic status/headers. The consumer adapter
delegates to the same common operation implementation used by other surfaces.
Path, query, and JSON-body parameters retain their declared extraction rules.

The Content-Type must be one explicit ASCII MIME `type/subtype` with nonempty
HTTP-token components. Whitespace, control characters, parameters, and
wildcards are rejected; Hydra never infers the value from a path, operation
name, or `output_type`. V1 requires exactly `surfaces: [http]`, unary delivery,
`raw_request: false`, and no CLI-specific options or typed
`http_error_responses`. Raw request plus raw response, SSE, and CLI/MCP/
TypeScript projection are rejected rather than degraded. Existing ordinary
operations and raw-request behavior remain unchanged.

**Rust API compatibility:** adding `raw_response` and
`raw_response_content_type` is source-breaking for Rust callers constructing
`Operation` with a struct literal; add `raw_response: false` and
`raw_response_content_type: None` when opting out. Existing YAML definitions
remain compatible because both fields have serde defaults. Adding
`http_raw_response_dispatch_fn` is source-breaking for exhaustive Rust
`GenerateConfig` literals; existing `hydra.yaml` files remain compatible via
the serde default `super::execute_generated_raw_response`.

## Design rules

- **No inference.** Method, path, parameter locations, and surface
  allowlists are declared. The generated router, schemas, and docs cannot
  disagree because none of them guess.
- **Validation is the product.** `hydra-core` rejects path placeholders
  without parameters, duplicate names, read/POST mismatches, empty or
  duplicate surface lists, and reserved identifiers at generation time —
  not at runtime.
- **Generated code is committed** and deterministic; `check` gates CI.
- **One dispatch function** per project routes every surface to the same
  operation implementation. Business logic never duplicates per surface.
- **Selective projection** via `surfaces: [http, mcp]` allowlists, with CLI
  command renames (`cli_command:`) when the public name should differ.

## Toolchain

Contributor gates and CI run the same pinned Rust channel, declared in
`rust-toolchain.toml` — the single source of truth. `rustup` selects that
channel automatically for every command in this repository, and CI installs
the same toolchain, failing its guard step if the installed compiler diverges
from the file.

## Releases & versioning

**Status: v0.4.3 is prepared for release at workspace version `0.4.3`.** The
signed annotated tag `v0.4.3` targets the preparation merge commit on `main`,
and the public release is non-draft and non-prerelease; all six workspace
packages are aligned with `0.4.3`. Hydra is **not** published to crates.io or
npm. Per-release contents with exact merge commits live in
[CHANGELOG.md](CHANGELOG.md); the per-repository consumer and
`Operation`/`GenerateConfig` literal inventory is in
[docs/consumer-compatibility.md](docs/consumer-compatibility.md).

### v0.4.3 release contents

The `v0.4.3` release carries the legacy `initialize` compatibility in
`hydra-mcp-http`, the `ttlMs`/`cacheScope` hints on `server/discover` and
`tools/list`, the opt-in typed request context, the pinned Rust toolchain and
the v0.4.2 release-documentation reconciliation. Its exact merged inputs are:

- #46 HYDRA-47 — `4a5b3a0a49bf86a47f0a8eb706b9102e9d603b0f`, opt-in typed
  request-context seam for generated HTTP handlers.
- #47 HYDRA-49 — `faa2db2a5b74c23773553bcc461dc0631c1c97c7`, README and
  CHANGELOG reconciliation with the live `v0.4.2` tag and release.
- #49 HYDRA-54 — `f7ad350b818315eb8e2a759368e52f651faf42ea`, Rust toolchain
  pinned to `1.101.0` with a CI drift guard.
- #48 HYDRA-52 — `ff142dab88bb47f501e8141e95f1c25ab64895f8`, legacy MCP
  `initialize` clients and modern caching hints.

### v0.4.2 release contents

The `v0.4.2` release adds the opt-in generated `describe` contract surfaces, the
declared-input rejection in generated HTTP handlers, and the optional declared
operation response schemas, plus the TypeScript fixture dependency bump. Its
exact merged inputs are:

- #39 HYDRA-40 — `d69d2582a659547634040a2320d106f85b6b25ee`, TypeScript
  fixture devDependency aligned with the Node 22 lockfile.
- #40 HYDRA-41 — `d644b00c1ec5f995a8ea081ff69e43a04792c5bf`, opt-in generated
  `describe` CLI subcommand and read-only contract route.
- #41 HYDRA-42 — `2356c77fc5cd83a027751a92ca0da84a2a313546`, generated HTTP
  handlers reject undeclared inputs before dispatch.
- #43 HYDRA-43 — `7752c344a2257397cb759e8534ae329f409ee0db`, OpenSpec design
  for declared operation response schemas (documents only).
- #44 HYDRA-46 — `ba8e8b4f2928bb66422900707bc727a5fa367f46`, optional
  `models:`/`output_schema:` declarations and their generated projections.

### v0.4.0 release contents

The `v0.4.0` release adds the stateless MCP Streamable HTTP runtime
(`hydra-mcp-http`), finite raw HTTP responses, the SSE consumer example and the
yanked-dependency remediation. Its exact merged inputs, with full commit SHAs,
are listed in [CHANGELOG.md](CHANGELOG.md#v040--2026-12-16).

Disclosure: `Cargo.lock` at the release target carries `serde_json` 1.0.151,
for which RUSTSEC-2026-0649/0650/0659 apply. The upgrade to 1.0.157 landed on
`main` after the authorized release target as #33 and is **not** part of the
`v0.4.0` tag.

### v0.3.0 release contents

The `v0.3.0` release carries the source-breaking Rust API additions and the
fourth, TypeScript client projection. Its exact merged inputs are:

- #10 / COD-486 — `9e0b6039c8ea0a1dd1cb7528ef5676c9be40a03a`, explicit CLI-only
  boolean presentation flags.
- #11 / COD-490 — `503c7f75cf9ff28e8ae2119f5b1d4f5582be15f4`, release-status
  documentation.
- #12 / COD-487 — `40984272cf3a9f77094383dae5f94f4432c3a273`, declared typed HTTP
  errors.
- #13 / COD-507 — `abb1c640bba4b8fbd654821c03f028d6d8a243f7`, rendered-help
  evidence.
- #14 / COD-508 — `b36ac5f3e998d9f87c81348702c0946db93f309b`, malformed HTTP-error
  constant validation.
- #15 / COD-510 — `a7ce4bd620907ae06b599a5cbea50685cd78959b`, the OpenSpec-only
  stateless MCP Streamable HTTP contract. It does **not** provide or advertise
  an MCP-over-HTTP runtime.
- #16 / COD-515 — `b210ff55147dbf5667b2c098c833a94a96126fba`, the TypeScript
  client projection.
- #17 / COD-521 — `a15cf8f90e94322d897b888bf34f0a3c25f338b9`, nested TypeScript
  JSON Schema grouping correction.
- #18 / COD-522 — `9ba68851c71d5e761a09389ea160419a6a5f68cb`, TypeScript fixture
  freshness and byte-identical regeneration coverage.

PR #19 / COD-523 supplied the `0.3.0` preparation metadata and compatibility
notes at the published target. Publication is complete, but this release does
not itself authorize a consumer to repin, regenerate, deploy, or publish a
downstream package; those actions remain separately owned and authorized.

Migration notes for an authorized consumer repin:

- For `v0.4.0`, Rust callers constructing `Operation` with struct literals must
  add `raw_response: false` and `raw_response_content_type: None`; callers
  constructing `GenerateConfig` with a struct literal must add
  `http_raw_response_dispatch_fn` (or use `GenerateConfig::default()`). YAML
  definitions need no change: the new fields are serde-defaulted.
- For `v0.3.0`, Rust callers constructing `Operation` with struct literals must add
  `cli_output_flags: vec![]` and `http_error_responses: vec![]`; exhaustive
  matches on `Surface` must handle `Surface::TsClient`.
- For `v0.3.0`, callers constructing `GenerateConfig` with a struct literal must
  add `ts_client_name` (or use `GenerateConfig::default()`), and callers
  constructing or destructuring `GeneratedArtifacts` must handle its
  `ts_client_ts` fourth artifact.
- Regenerate and commit all four generated artifacts after pinning the exact
  published tag. The TypeScript projection maps `i64`-sized values to
  JavaScript `number` with an IEEE-754 precision boundary, and named results
  remain opaque `Record<string, unknown>` aliases in this release line.
- The immutable published `v0.4.0` tag can be used in a consumer git dependency
  after that consumer's own authorization and regeneration gates are satisfied
  (`v0.3.0` remains an immutable historical pin):

  ```toml
  hydra-core = { git = "https://github.com/TechGodHQ/hydra", tag = "v0.4.0" }
  hydra-codegen = { git = "https://github.com/TechGodHQ/hydra", tag = "v0.4.0" }
  ```

- **Historical tags are immutable.** Tags `v0.1.0` … `v0.2.1` were cut from
  commits whose workspace manifests still said `0.1.0`; they are reproducible
  git pins and will never be moved or rewritten. From v0.2.2 onward the
  manifest version agrees with the tag at the moment of tagging.
- **What v0.2.2 covered:** merged PRs [#6](https://github.com/TechGodHQ/hydra/pull/6)
  (DeepSec tracer example), [#7](https://github.com/TechGodHQ/hydra/pull/7)
  (layered agent context), and [#8](https://github.com/TechGodHQ/hydra/pull/8)
  (unary cursor pagination fixture) — release metadata, reference coverage,
  and documentation/context changes. No production changes under `crates/*/src`.
  Its annotated tag resolves to
  `afd8303da577898db06212d87e0fd1d4a32a4d3b`.
- **Consumers pin git tags, not crates.io.** Consumers may pin the published
  `v0.2.2` tag and regenerate:
  `hydra-core = { git = "https://github.com/TechGodHQ/hydra", tag = "v0.2.2" }`
  (same shape for `hydra-codegen`), then re-run
  `cargo run -p hydra-codegen -- write` in their own repo and commit the
  regenerated surfaces. Consumer repins remain separately authorized and
  tracked in COD-478 (Iris) and COD-479 (Rite).

## License

MIT.
