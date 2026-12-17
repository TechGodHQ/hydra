# TypeScript client surface example

This example is a small consumer boundary for Iris. `api/operations.yaml` is
checked in from Iris's current operation definition so the generator can be
run and typechecked without making the Hydra repository depend on the Iris
checkout at build time. The follow-up Iris ticket wires the same generated
surface into `TechGodHQ/iris` and publishes the SDK.

## Generate and typecheck

```bash
npm install
npm run generate
npm run check:generated
npm run typecheck
npm run test:sse
```

The generated module is `generated/ts-client/index.ts`. It has no runtime
package dependencies and uses the platform `fetch` API. `IrisClient` accepts an
absolute `baseUrl`, an optional deployment bearer token, and an injectable
`fetch` implementation for tests. `listThreads` demonstrates optional query
pagination; path parameters are URL-encoded, body parameters are JSON encoded,
and non-2xx responses throw the generated `ApiError` with status and parsed
body.

The fixture's SSE operation opts into the generated streaming surface with an
explicit `ts_client` allowlist. `subscribeEvents` returns
`AsyncIterable<SseFrame>` (`{ event, data, id? }`) and accepts an optional
`{ signal?: AbortSignal }`; the records are uninterpreted framing data, not
typed domain events. The generated parser implements the bounded framing and
lifecycle contract documented in the repository README (fatal UTF-8, LF/CRLF/
bare-CR delimiters with CR lookahead, frame-local event/data/id, a 1,048,576
byte per-frame limit, `text/event-stream` MIME validation, and prompt
abort/return cancellation). It is not browser `EventSource` and does not
reconnect, retry, replay, use `Last-Event-ID`, or infer event schemas.
