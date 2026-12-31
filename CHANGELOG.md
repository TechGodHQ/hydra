# Changelog

All notable changes to Hydra are recorded here. Every released version is cut
from a signed annotated git tag; tags are immutable and are never moved. Each
entry names the squash-merged PR and its exact merge commit on `main`.

Hydra is a set of Rust crates plus examples. It is **not** published to
crates.io or npm; "released" means a public, non-draft GitHub release at an
immutable signed tag. Consumers pin git tags, not registry versions.

See [`docs/consumer-compatibility.md`](docs/consumer-compatibility.md) for the
per-repository consumer and `Operation`/`GenerateConfig` literal inventory.

## v0.4.3

Prepared at workspace version `0.4.3`. The signed annotated tag `v0.4.3`
targets this preparation's merge commit on `main`, and the public,
non-draft, non-prerelease GitHub release carries this entry. Not published to
crates.io or npm.

Changes merged to `main` after the `v0.4.2` release target
(`98995568fc7e80c54f82d8e4c95ad6fce9681ac8`):

- #46 HYDRA-47 — `4a5b3a0a49bf86a47f0a8eb706b9102e9d603b0f`, opt-in typed
  request-context seam for generated HTTP handlers: a defaulted
  `GenerateConfig.request_context` table declares an explicit operation set or
  project-wide scope plus a consumer-owned context type, request-parts
  extractor and typed rejection mapper. Opted-in handlers extract the context
  from request parts before the body-consuming extractor and pass
  `Option<&Context>` as a separate dispatch argument; a typed rejection takes
  the consumer-mapped response path with no dispatch call. `examples/notes`
  opts in `create_note` and `ingest_batch`. Definitions and configs without the
  table regenerate byte-identically.
- #47 HYDRA-49 — `faa2db2a5b74c23773553bcc461dc0631c1c97c7`, README and
  CHANGELOG reconciled with the live `v0.4.2` tag and release: the release
  status block names `v0.4.2` with its tag object and exact peel target, the
  CHANGELOG is retitled `v0.4.2 — 2026-12-26` and the stale
  unauthorised/unpublished preface is removed.
- #49 HYDRA-54 — `f7ad350b818315eb8e2a759368e52f651faf42ea`, the root
  `rust-toolchain.toml` pins channel `1.101.0` with `clippy` and `rustfmt`;
  both CI jobs install exactly that channel and fail if the installed compiler
  diverges, and the README Toolchain note names the file as the single source
  of truth.
- #48 HYDRA-52 — `ff142dab88bb47f501e8141e95f1c25ab64895f8`, `hydra-mcp-http`
  serves clients that open with `initialize` at MCP `2025-11-25`, `2025-06-18`
  or `2025-03-26` beside `2026-07-28`; legacy answers are JSON-only with no
  sessions and no SSE, and modern `server/discover` and `tools/list` results
  carry `ttlMs: 0` and `cacheScope: "public"`.

Consumer notes: `server/discover` and `tools/list` now carry `ttlMs` and
`cacheScope`, and clients that open with `initialize` at a legacy revision are
served. Consumers still on `v0.4.0` or `v0.4.1` also pick up the `v0.4.2`
rejection of undeclared inputs (HYDRA-42), so they have to regenerate their
HTTP output.

## v0.4.2 — 2026-12-26

Released 2026-12-26T23:48:26Z UTC as
[Hydra v0.4.2](https://github.com/TechGodHQ/hydra/releases/tag/v0.4.2) (public,
non-draft, non-prerelease). Signed annotated tag object
`027388a07d8965b7586803b5756a1f1eaa473199` peels to the exact release target
`98995568fc7e80c54f82d8e4c95ad6fce9681ac8` (#45); all six workspace packages
report `0.4.2` at that target. Not published to crates.io or npm.

- #39 HYDRA-40 — `d69d2582a659547634040a2320d106f85b6b25ee`,
  `examples/ts-client` TypeScript devDependency 5.9.2 → 7.1.2 with a Node 22
  re-resolved `package-lock.json`; the strict `tsconfig.json` is unchanged.
- #40 HYDRA-41 — `d644b00c1ec5f995a8ea081ff69e43a04792c5bf`, opt-in generated
  `describe` contract surfaces: a generated CLI `describe` subcommand and a
  read-only GET contract route read from one committed
  `generated/contract.json`; artifacts remain byte-identical when neither
  surface is set.
- #41 HYDRA-42 — `2356c77fc5cd83a027751a92ca0da84a2a313546`, generated HTTP
  handlers now reject undeclared inputs before the
  consumer dispatch runs: an undeclared query key or top-level JSON body key
  returns `400` with `{"error":"undeclared input","operation":…,"location":…,"key":…,"declared":[…]}`
  on unary, raw-request and raw-response routes, including operations that
  declare no query parameters. Both MCP runtimes reject a tool argument that
  is not in the tool's `inputSchema` properties when the schema sets
  `additionalProperties: false`, with JSON-RPC `-32602` naming the tool, the
  argument and the declared names; the consumer dispatch is not called.
  Generated code also exposes `GENERATED_INPUT_NAMES` and
  `reject_undeclared_query` so hand-bound SSE handlers apply the same check.
  **This is on by default with no off switch.** Callers that send only
  declared inputs, including an omitted optional input, are unchanged; callers
  that send undeclared query keys, top-level body keys or MCP arguments will
  start receiving errors.
- #43 HYDRA-43 — `7752c344a2257397cb759e8534ae329f409ee0db`, OpenSpec design
  for declared operation response schemas: an optional top-level `models:` map
  of named JSON Schema values and an optional per-operation `output_schema:`
  reference, the documented JSON Schema subset with closed-by-default objects,
  and the contract/MCP/TypeScript projections it specifies. Design documents
  only; no crate, generated-artifact, version or dependency change.
- #44 HYDRA-46 — `ba8e8b4f2928bb66422900707bc727a5fa367f46`, optional `models:`
  map plus per-operation `output_schema:`, validation of the documented JSON
  Schema subset with exact `#/models/<Name>` refs and closed-by-default
  objects, the sorted `models` table in `contract.json`, self-contained MCP
  `outputSchema` with sorted `$defs`, and named TypeScript model/result/event
  types; undeclared projects regenerate byte-identically.

## v0.4.1 — 2026-12-17

Released 2026-12-17T17:05:29Z UTC as [Hydra v0.4.1](https://github.com/TechGodHQ/hydra/releases/tag/v0.4.1)
(public, non-draft, non-prerelease). Signed annotated tag object
`29cce087bff713cf3d1247e9901aba0025e28ec5` peels to the exact release target
`6e9f88371221836c3a0c581a95b6dca9ec17e5f9` (`#38`); all six workspace packages
report `0.4.1` at that target. Not published to crates.io or npm.

### Added

- #35 HYDRA-36 — `d90aaa7c214745f69690e8ab5e172367a44070f7`, `hydra-mcp-stdio`
  answers non-empty invalid JSON with JSON-RPC `-32700` (`id: null`), answers MCP
  `ping` with `{}`, keeps notifications unanswered, and carries in-crate unit
  tests for initialize, tools/list, tools/call success and error, unknown method,
  notification, malformed JSON and ping.
- #37 HYDRA-28 — `bb81f5b897bd1ef4f5703299609a4c406218f7ba`, explicit
  `ts_client` SSE opt-in generating a zero-runtime-dependency streaming client;
  SSE stays out of the default client and out of MCP/`raw_request`.
- #36 HYDRA-31 — `4ba134bd07f2f48971182790c5b848a681ecc88c`, this changelog and
  the consumer compatibility inventory.

### Changed

- #34 HYDRA-37 — `6d1322c91466032d55e80fb20d7b28a3e5d2539e`, six rule-specific
  tests in `crates/hydra-core/tests/validate.rs`, each asserting that rule's own
  diagnostic text plus a passing control.
- #33 HYDRA-38 — `1520fc81f2aacf1a942fe98ab9d1cc700e2ed8ce`, CI runs
  build/test/clippy with `--locked` and adds a `Dependency Audit` job
  (`cargo audit --deny yanked`); `Cargo.lock` moves `serde_json` 1.0.151 →
  1.0.157, clearing RUSTSEC-2026-0649/0650/0659.
- #38 HYDRA-39 — `6e9f88371221836c3a0c581a95b6dca9ec17e5f9`, `0.4.1` workspace
  metadata preparation; this commit is the release target.

## v0.4.0 — 2026-12-16

Released 2026-12-17T05:53:31Z UTC as [Hydra v0.4.0](https://github.com/TechGodHQ/hydra/releases/tag/v0.4.0)
(public, non-draft, non-prerelease, latest). Signed annotated tag object
`6a71c642df1b07f8d9ba8596c36c8b36413fe269` peels to the exact release target
`add5eb52d5629ad6061b383c3c35caeb65208524` (`#30`); all six workspace packages
report `0.4.0` at that target. Not published to crates.io or npm.

### Added

- #21 — `303ba7af54b2c54752c59c1e3a60828290f79e75`, stateless MCP Streamable
  HTTP: new `hydra-mcp-http` crate with an Axum runtime for MCP `2026-07-28`,
  explicit Origin/media-type/metadata/header validation, fail-closed tool
  manifest checks, stateless discover/list/call envelopes, and shared Notes
  stdio/HTTP location-aware dispatch.
- #22 — `5816ff4bb85fde3b569cd3c9f1a193e68c7c5f90`, MCP HTTP rejection and
  loopback acceptance coverage, including inbound-only Origin policy and
  OpenSpec task records.
- #23 — `4f7b54a6f9d97c1d5a990053c3274148b925abc8`, SSE consumer example in
  `examples/notes` with generated-surface regression coverage.
- #24 — `6bf9d0edf50d65136c5881e6cc0a461451220405`, finite raw HTTP responses:
  new `Operation` fields `raw_response` and `raw_response_content_type`, new
  `GenerateConfig` field `http_raw_response_dispatch_fn`, and a generated binding
  type-annotated as `Vec<u8>` so a streaming-body dispatcher fails to compile.

### Changed

- #20 — `94a5c15da35d6b63351b4eae1b93f98743fbbe6b`, README v0.3.0 release-status
  reconciliation.
- #25 — `20637d6c6c125c1b98056bc7fdabf41ecd510ada`, resolve clippy 1.100
  `map_unwrap_or` findings across the workspace.
- #30 — `add5eb52d5629ad6061b383c3c35caeb65208524`, prepare `0.4.0` workspace
  metadata; all six workspace packages aligned at the tag.

### Fixed

- Loader hardening series (#26, #29, #28; `5d8b86d2902c5baa3636a043e72c2c960e9dc2b3`,
  `22f2985f1861479dc4e7726e5d25f44696082c43`,
  `7edb6982f535d5db552f072aaa484cb464244738`) — rejects empty, malformed and
  non-string `http_error_responses` `const` declarations at load time with the
  definition file, operation, response and field named, instead of silently
  coercing values, collapsing them to a dynamic field, or failing deep inside
  serde.
- #31 — `a2932d59de05c0814a62b67723125f805476978c`, replace yanked
  `pin-project-lite` 0.2.17 with 0.2.19 in `Cargo.lock`.
- #32 — `f7c59eec7a90867081a52d73b8052c90748fc3fe`, finish the yanked-pin
  remediation and pin the raw-response compile fixture's own lockfile.

### Known issue at the tag

`Cargo.lock` at the `v0.4.0` target carries `serde_json` 1.0.151, for which the
RustSec database lists RUSTSEC-2026-0649, RUSTSEC-2026-0650 and RUSTSEC-2026-0659
(fixed in >= 1.0.157). `cargo audit --deny yanked` therefore exits non-zero at
this exact target. The upgrade landed on `main` after the authorized release
target as #33 (`1520fc8`); it is not part of the `v0.4.0` tag.

### Rust source compatibility

`0.4.0` is additive for YAML definitions (all new fields are `#[serde(default)]`)
but source-breaking for Rust struct literals:

- `Operation` literals must add `raw_response` and `raw_response_content_type`.
- `GenerateConfig` literals must add `http_raw_response_dispatch_fn`, or use
  `GenerateConfig::default()` and override fields.
- `Surface` and `GeneratedArtifacts` are unchanged in `0.4.0`.

## v0.3.0 — 2026-09-25

Released 2026-09-25T19:43:39Z UTC as [Hydra v0.3.0](https://github.com/TechGodHQ/hydra/releases/tag/v0.3.0)
(public, non-draft, non-prerelease). Signed annotated tag object
`a663045a704ca500d3f2b0ea471906dd42ae8674` peels to the exact release target
`4b518b76ea9f731d75ae3e53f536f669dd493791` (`#19`); all five workspace packages
of that line report `0.3.0`. Not published to crates.io or npm.

### Added

- #10 — `9e0b6039c8ea0a1dd1cb7528ef5676c9be40a03a`, explicit CLI-only boolean
  presentation flags (`cli_output_flags`), with collision validation against the
  exact emitted long option.
- #12 — `40984272cf3a9f77094383dae5f94f4432c3a273`, declared typed HTTP error
  responses (`http_error_responses`) with generated constructors.
- #16 — `b210ff55147dbf5667b2c098c833a94a96126fba`, generated TypeScript client
  surface (`Surface::TsClient`, `ts_client_ts` artifact, `ts_client_name`
  config).
- #18 — `9ba68851c71d5e761a09389ea160419a6a5f68cb`, TypeScript fixture
  freshness and byte-identical regeneration coverage in CI.

### Changed

- #11 — `503c7f75cf9ff28e8ae2119f5b1d4f5582be15f4`, README v0.2.2 release-status
  reconciliation.
- #13 — `abb1c640bba4b8fbd654821c03f028d6d8a243f7`, rendered `--help` regression
  evidence for output flags.
- #15 — `a7ce4bd620907ae06b599a5cbea50685cd78959b`, OpenSpec-only stateless MCP
  Streamable HTTP contract. It does not provide or advertise an MCP-over-HTTP
  runtime; the runtime arrived in `v0.4.0` (#21).
- #17 — `a15cf8f90e94322d897b888bf34f0a3c25f338b9`, precedence-aware nested
  TypeScript JSON Schema grouping.
- #19 — `4b518b76ea9f731d75ae3e53f536f669dd493791`, `0.3.0` manifest preparation
  and compatibility notes; this commit is the release target.

### Fixed

- #14 — `b36ac5f3e998d9f87c81348702c0946db93f309b`, reject malformed HTTP error
  constants at load time while preserving omitted dynamic fields.

### Rust source compatibility

`0.3.0` is additive for YAML definitions but source-breaking for Rust struct
literals:

- `Operation` literals must add `cli_output_flags` and `http_error_responses`.
- `GenerateConfig` literals must add `ts_client_name` (or use
  `GenerateConfig::default()`, which existed by then).
- `GeneratedArtifacts` gained the fourth artifact `ts_client_ts`; code that
  destructures or constructs it must handle it, and exhaustive `Surface` matches
  must handle `Surface::TsClient`.

## v0.2.2 — 2026-09-13

Released 2026-09-13T08:43:31Z UTC. Signed annotated tag object
`5ff3ffc6079ee6f0de817a1ebb193c3e74c6d87a` peels to
`afd8303da577898db06212d87e0fd1d4a32a4d3b`; manifests report `0.2.2` at that
target. Contents: #6 `4989b4967a9027d19d4cc2ea05239813b4131818` (DeepSec
security-scan example), #7 `91a7ca537d9bc072d5dd1af779eb2afc7d4bc164` (layered
agent context), #8 `a68c3e5f30d4c3d4008bebb56ad52a776c9efe05` (unary cursor
pagination fixture), #9 `afd8303da577898db06212d87e0fd1d4a32a4d3b` (manifest
alignment and release notes). No production changes under `crates/*/src`.

## Earlier tags (no GitHub release object)

These annotated tags are reproducible git pins and are never moved. Their target
commits still declared workspace version `0.1.0`; from `v0.2.2` onward the
manifest version agrees with the tag.

- `v0.2.1` — tag `531f9c9717b654bed7fdbff68dd0a504c1a80ab0` → `c524ccc78266ff5b50d760a36812f7880b95f2a1`
  (2026-08-24): JSON batch operation reference (#5) and the DeepSec boundary
  specification (#4).
- `v0.2.0` — tag `ec11425ffe09ffd9b27ec0bb2f227cd52142c1f5` → `c3923dca65acfca6f62a91afbaaaf2afad25da13`
  (2026-08-19): JSON parameters with declared schemas and CLI representation
  overrides (#3).
- `v0.1.1` — tag `d9cb3f7fb59cd2e6fccaec9aaa03c712ad926617` → `7a13a51bd1f4a895423e6e4d919abc2846151e33`
  (2026-08-19): raw-request passthrough for webhook HMAC (#1) and standing gate
  policy docs (#2).
- `v0.1.0` — tag `5d43efc879536f0fe644912d3434c34dd5adfe9a` → `f6ef2e6e64ddf97124cb1bb1c743d9cec23a9fd0`
  (2026-08-18): first tagged release — `hydra-core`, `hydra-codegen`,
  `hydra-mcp-stdio` and the Notes example.
