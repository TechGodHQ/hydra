# Tasks

## Spec review

- [ ] 1. Review and merge this OpenSpec-only contract before any model,
  generator, example, artifact or consumer implementation begins.

## Core model and validation (blocked by spec review)

- [ ] 2. Add serde-defaulted `models: BTreeMap<String, ModelSchema>` to
  `ApiDefinition` and `output_schema: Option<String>` to `Operation`, preserving
  existing YAML loading and Rust literal compatibility rules.
- [ ] 3. Validate model names, the supported JSON Schema subset, `$ref`
  targets, object closure defaults, `output_schema` references, raw-operation
  rejection and generated-identifier collisions with named diagnostics.
- [ ] 4. Add focused validation tests for every rejection family and for the
  empty-declaration byte-identity path.

## Surface projections (blocked by spec review)

- [ ] 5. Extend `hydra-codegen` contract emission with the sorted `models`
  table and per-operation `output_schema`, omitting both when undeclared so
  existing contract bytes are unchanged.
- [ ] 6. Emit self-contained MCP `outputSchema` values with rewritten
  `#/$defs` references for declaring unary tools; leave undeclared tools and
  SSE behavior unchanged.
- [ ] 7. Emit deterministic TypeScript model declarations, result aliases and
  SSE payload aliases from the supported subset, with identifier-collision
  validation and opaque aliases preserved for undeclared outputs.
- [ ] 8. Add codegen/freshness tests covering declaration, composition,
  nullable/optional distinction, open objects, free-form values, recursion,
  enum aliases and byte identity when nothing is declared.

## Examples and truth checks (blocked by spec review)

- [ ] 9. Demonstrate the contract in `examples/notes` with a model-bearing
  operation and a CI truth test that validates a real serde-serialized value
  against the declared schema.
- [ ] 10. Demonstrate the TypeScript side in `examples/ts-client` (or the
  Notes ts-client fixture) with a named model and a validation check against
  the generated declaration/schema.
- [ ] 11. Update `README.md` and `docs/consumer-compatibility.md` with the
  declaration syntax, projections, truth-check obligation and migration
  effects; record that no consumer repin is authorized.

## Verification evidence

- [ ] 12. Run the full Hydra gates on the implemented head: locked
  build/test, strict Clippy/fmt, `hydra check` in all examples, two-write byte
  identity, TypeScript gates, `creed diff`, `git diff --check`; record actual
  commands, outputs and exit codes.
- [ ] 13. Record the exact tested head and state explicitly that no release,
  tag, publication, deployment or consumer repin occurred.
