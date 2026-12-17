import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";

import { IrisClient } from "../generated/ts-client/index.ts";

const encoder = new TextEncoder();
const LIMIT = 1_048_576;

function sseResponse(chunks: Array<string | Uint8Array>, contentType: string | null = "text/event-stream; charset=utf-8"): Response {
  let index = 0;
  const body = new ReadableStream<Uint8Array>({
    pull(controller) {
      if (index < chunks.length) {
        const chunk = chunks[index++];
        controller.enqueue(typeof chunk === "string" ? encoder.encode(chunk) : chunk);
      } else {
        controller.close();
      }
    },
  });
  return new Response(body, {
    status: 200,
    headers: contentType === null ? {} : { "content-type": contentType },
  });
}

function clientFor(fetchImpl: typeof globalThis.fetch): IrisClient {
  return new IrisClient({ baseUrl: "http://127.0.0.1:9", fetch: fetchImpl });
}

async function collect(iterable: AsyncIterable<{ event: string; data: string; id?: string }>, limit = 100) {
  const out: Array<{ event: string; data: string; id?: string }> = [];
  for await (const frame of iterable) {
    out.push(frame);
    if (out.length >= limit) throw new Error("too many frames");
  }
  return out;
}

function byteChunks(text: string, cuts: number[]): Uint8Array[] {
  const bytes = encoder.encode(text);
  const chunks: Uint8Array[] = [];
  let previous = 0;
  for (const cut of cuts) {
    chunks.push(bytes.slice(previous, cut));
    previous = cut;
  }
  chunks.push(bytes.slice(previous));
  return chunks;
}

test("decodes split multibyte UTF-8 and one initial BOM across chunks", async () => {
  const text = "\uFEFFdata: 😀\n\n";
  const chunks = byteChunks(text, [1, 2, 3, 9, 10, 11, 12]);
  assert.deepEqual(await collect(clientFor(async () => sseResponse(chunks)).subscribeEvents()), [
    { event: "message", data: "😀" },
  ]);
});

test("rejects malformed and truncated UTF-8", async () => {
  const malformed = clientFor(async () =>
    sseResponse([new Uint8Array([0x64, 0x61, 0x74, 0x61, 0x3a, 0x20, 0xff, 0x0a, 0x0a])]),
  );
  await assert.rejects(collect(malformed.subscribeEvents()), TypeError);

  const truncated = clientFor(async () =>
    sseResponse([new Uint8Array([0x64, 0x61, 0x74, 0x61, 0x3a, 0x20, 0xf0, 0x9f])]),
  );
  await assert.rejects(collect(truncated.subscribeEvents()), TypeError);
});

test("recognizes split CRLF, bare CR, and LF delimiters", async () => {
  const client = clientFor(async () =>
    sseResponse([
      "data: a\r",
      "\n\r",
      "\ndata: b\r\rdata: c\ndata: d\n\n",
    ]),
  );
  assert.deepEqual(await collect(client.subscribeEvents()), [
    { event: "message", data: "a" },
    { event: "message", data: "b" },
    { event: "message", data: "c\nd" },
  ]);
});

test("joins multiline data and ignores comments and unknown fields", async () => {
  const client = clientFor(async () =>
    sseResponse([
      ": this is a comment\nunknown: value\nlast-event-id: 9\ndata: first\ndata: second\n\n",
      "data:  two spaces\n\n",
    ]),
  );
  assert.deepEqual(await collect(client.subscribeEvents()), [
    { event: "message", data: "first\nsecond" },
    { event: "message", data: " two spaces" },
  ]);
});

test("distinguishes empty data from no data and resets frame-local fields", async () => {
  const client = clientFor(async () =>
    sseResponse([
      "event: named\n\n",
      "data:\n\n",
      "data\n",
      "\n",
    ]),
  );
  assert.deepEqual(await collect(client.subscribeEvents()), [
    { event: "message", data: "" },
    { event: "message", data: "" },
  ]);
});

test("keeps the last event and id, permits empty id, ignores NUL id, and resets ids", async () => {
  const client = clientFor(async () =>
    sseResponse([
      "event: first\nevent: second\nid: 1\nid: 2\nid: 3\u0000\ndata: x\n\n",
      "data: y\n\n",
      "id\ndata: z\n\n",
      "id: 9\nevent: \ndata: w\n\n",
    ]),
  );
  assert.deepEqual(await collect(client.subscribeEvents()), [
    { event: "second", data: "x", id: "2" },
    { event: "message", data: "y" },
    { event: "message", data: "z", id: "" },
    { event: "message", data: "w", id: "9" },
  ]);
});

test("does not dispatch incomplete EOF frames or unterminated lines", async () => {
  assert.deepEqual(
    await collect(clientFor(async () => sseResponse(["data: x\n"])).subscribeEvents()),
    [],
  );
  assert.deepEqual(
    await collect(clientFor(async () => sseResponse(["data: x\r\r"])).subscribeEvents()),
    [{ event: "message", data: "x" }],
  );
  assert.deepEqual(
    await collect(clientFor(async () => sseResponse(["data: x\r"])).subscribeEvents()),
    [],
  );
  assert.deepEqual(
    await collect(clientFor(async () => sseResponse(["data: x"])).subscribeEvents()),
    [],
  );
});

test("dispatches a frame at exactly the byte limit and rejects one byte over", async () => {
  const value = "a".repeat(LIMIT - "data: ".length - 2);
  const exact = `data: ${value}\r\r`;
  assert.equal(encoder.encode(exact).length, LIMIT);
  const frames = await collect(clientFor(async () => sseResponse([exact])).subscribeEvents());
  assert.equal(frames.length, 1);
  assert.equal(frames[0].data.length, value.length);

  const overflow = `data: ${value}a\r\r`;
  await assert.rejects(
    collect(clientFor(async () => sseResponse([overflow])).subscribeEvents()),
    RangeError,
  );

  const comment = ":" + "x".repeat(LIMIT);
  await assert.rejects(
    collect(clientFor(async () => sseResponse([comment])).subscribeEvents()),
    RangeError,
  );
});

test("exact-limit CR split with LF is oversized; non-LF starts the next frame budget", async () => {
  const value = "a".repeat(LIMIT - "data: ".length - 2);
  const atLimitThroughCr = `data: ${value}\r\r`;
  assert.equal(encoder.encode(atLimitThroughCr).length, LIMIT);

  await assert.rejects(
    collect(clientFor(async () => sseResponse([atLimitThroughCr, "\n"])).subscribeEvents()),
    RangeError,
  );

  assert.deepEqual(
    await collect(clientFor(async () => sseResponse([atLimitThroughCr, "data: b\r\r"])).subscribeEvents()),
    [
      { event: "message", data: value },
      { event: "message", data: "b" },
    ],
  );

  const nextValue = "b".repeat(LIMIT - "data: ".length - 2);
  assert.deepEqual(
    await collect(
      clientFor(async () => sseResponse([atLimitThroughCr, `data: ${nextValue}\r\r`])).subscribeEvents(),
    ),
    [
      { event: "message", data: value },
      { event: "message", data: nextValue },
    ],
  );
});

test("trailing CR stays pending until the next byte or EOF", async () => {
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  const body = new ReadableStream<Uint8Array>({
    start(value) {
      controller = value;
    },
  });
  const client = clientFor(async () =>
    new Response(body, {
      status: 200,
      headers: { "content-type": "text/event-stream" },
    }),
  );
  const iterator = client.subscribeEvents()[Symbol.asyncIterator]();
  controller.enqueue(encoder.encode("data: x\r"));
  const pending = iterator.next();
  await new Promise((resolve) => setTimeout(resolve, 40));
  let settled = false;
  pending.then(() => {
    settled = true;
  });
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.equal(settled, false, "trailing CR must not flush speculatively");
  controller.enqueue(encoder.encode("\n\n"));
  assert.deepEqual(await pending, {
    value: { event: "message", data: "x" },
    done: false,
  });
  controller.close();
  assert.deepEqual(await iterator.next(), { value: undefined, done: true });
});

test("iterator return during delimiter lookahead resolves the pending next", async () => {
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  let cancelled = false;
  const body = new ReadableStream<Uint8Array>({
    start(value) {
      controller = value;
    },
    cancel() {
      cancelled = true;
    },
  });
  const client = clientFor(async () =>
    new Response(body, {
      status: 200,
      headers: { "content-type": "text/event-stream" },
    }),
  );
  const iterator = client.subscribeEvents()[Symbol.asyncIterator]();
  controller.enqueue(encoder.encode("data: x\r"));
  const pending = iterator.next();
  await new Promise((resolve) => setTimeout(resolve, 30));
  assert.deepEqual(await iterator.return(), { value: undefined, done: true });
  assert.deepEqual(await pending, { value: undefined, done: true });
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.equal(cancelled, true);
  assert.deepEqual(await iterator.next(), { value: undefined, done: true });
});

test("AbortSignal rejects a pending next while lookahead is unresolved", async () => {
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  const body = new ReadableStream<Uint8Array>({
    start(value) {
      controller = value;
    },
  });
  const client = clientFor(async () =>
    new Response(body, {
      status: 200,
      headers: { "content-type": "text/event-stream" },
    }),
  );
  const abort = new AbortController();
  const iterator = client.subscribeEvents({}, { signal: abort.signal })[Symbol.asyncIterator]();
  controller.enqueue(encoder.encode("data: x\r"));
  const pending = iterator.next();
  await new Promise((resolve) => setTimeout(resolve, 30));
  abort.abort();
  await assert.rejects(pending, (error: Error) => error.name === "AbortError");
});

test("AbortSignal rejects before fetch settles and aborts the request", async () => {
  let seenSignal!: AbortSignal;
  const client = clientFor(
    async (_url, init) =>
      new Promise<Response>((_resolve, reject) => {
        seenSignal = init.signal as AbortSignal;
        init.signal?.addEventListener("abort", () => {
          reject(new DOMException("aborted", "AbortError"));
        });
      }),
  );
  const abort = new AbortController();
  const pending = client.subscribeEvents({}, { signal: abort.signal })[Symbol.asyncIterator]().next();
  await new Promise((resolve) => setTimeout(resolve, 20));
  abort.abort();
  await assert.rejects(pending, (error: Error) => error.name === "AbortError");
  assert.equal(seenSignal.aborted, true);
});

test("iterator return while fetch and read are pending resolves promptly", async () => {
  let seenSignal!: AbortSignal;
  const client = clientFor(
    async (_url, init) =>
      new Response(
        new ReadableStream<Uint8Array>({
          start() {
            seenSignal = init.signal as AbortSignal;
          },
        }),
        { status: 200, headers: { "content-type": "text/event-stream" } },
      ),
  );
  const iterator = client.subscribeEvents()[Symbol.asyncIterator]();
  const pending = iterator.next();
  await new Promise((resolve) => setTimeout(resolve, 20));
  const started = Date.now();
  assert.deepEqual(await iterator.return(), { value: undefined, done: true });
  assert.deepEqual(await pending, { value: undefined, done: true });
  assert.ok(Date.now() - started < 1000);
  assert.equal(seenSignal.aborted, true);
});

test("sends bearer auth and event-stream accept headers without a JSON body", async () => {
  let seen: { url?: string; method?: string; accept?: string; authorization?: string; body?: unknown } = {};
  const client = new IrisClient({
    baseUrl: "http://127.0.0.1:9/base",
    token: "secret-token",
    fetch: async (input, init) => {
      seen = {
        url: String(input),
        method: init?.method,
        accept: new Headers(init?.headers).get("accept") ?? undefined,
        authorization: new Headers(init?.headers).get("authorization") ?? undefined,
        body: init?.body,
      };
      return sseResponse(["data: ok\n\n"]);
    },
  });
  assert.deepEqual(await collect(client.subscribeEvents({ provider: "p1", thread_id: "t1" })), [
    { event: "message", data: "ok" },
  ]);
  assert.equal(seen.url, "http://127.0.0.1:9/base/v1/events?provider=p1&thread_id=t1");
  assert.equal(seen.method, "GET");
  assert.equal(seen.accept, "text/event-stream");
  assert.equal(seen.authorization, "Bearer secret-token");
  assert.equal(seen.body, undefined);
});

test("pre-stream HTTP, MIME, body, and network errors reject pending next", async () => {
  const httpError = clientFor(async () =>
    new Response(JSON.stringify({ error: "bad" }), {
      status: 503,
      headers: { "content-type": "application/json" },
    }),
  );
  await assert.rejects(collect(httpError.subscribeEvents()), (error: Error & { status?: number; body?: unknown }) => {
    assert.equal(error.name, "ApiError");
    assert.equal(error.status, 503);
    assert.deepEqual(error.body, { error: "bad" });
    return true;
  });

  const wrongMime = clientFor(async () =>
    new Response("hello", { status: 200, headers: { "content-type": "application/json" } }),
  );
  await assert.rejects(collect(wrongMime.subscribeEvents()), /Content-Type/);

  const missingBody = clientFor(async () =>
    new Response(null, { status: 200, headers: { "content-type": "text/event-stream" } }),
  );
  await assert.rejects(collect(missingBody.subscribeEvents()), /no body/);

  const network = clientFor(async () => {
    throw new Error("socket down");
  });
  await assert.rejects(collect(network.subscribeEvents()), /socket down/);
});

test("real fetch loopback streams frames and releases the server", async () => {
  const server = http.createServer((request, response) => {
    assert.equal(request.headers.accept, "text/event-stream");
    assert.equal(new URL(request.url ?? "/", "http://127.0.0.1").search, "?provider=p1");
    response.writeHead(200, { "content-type": "text/event-stream; charset=utf-8" });
    response.write("data: one\n\n");
    setTimeout(() => {
      response.write("event: two\ndata: 2\n\n");
      response.end();
    }, 10);
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  if (address === null || typeof address === "string") throw new Error("no loopback port");
  const client = new IrisClient({ baseUrl: `http://127.0.0.1:${address.port}` });
  try {
    assert.deepEqual(await collect(client.subscribeEvents({ provider: "p1" })), [
      { event: "message", data: "one" },
      { event: "two", data: "2" },
    ]);
  } finally {
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});
