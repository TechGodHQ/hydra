/** One uninterpreted Server-Sent Events framing record. */
export interface SseFrame {
  /** Event name; an absent or empty event field is dispatched as "message". */
  event: string;
  /** Data lines joined with one newline; an empty data field dispatches "". */
  data: string;
  /** Last valid id field in this frame, including an empty string when declared empty. */
  id?: string;
}

const MAX_SSE_FRAME_BYTES = 1_048_576;

class SseFrameParser {
  private readonly decoder = new TextDecoder("utf-8", {
    fatal: true,
    ignoreBOM: true,
  });
  private readonly encoder = new TextEncoder();
  private firstCharacter = true;
  private frameBytes = 0;
  private pendingCarriageReturn = false;
  private line = "";
  private event = "";
  private data: string[] = [];
  private id: string | undefined = undefined;
  private idSeen = false;
  private finished = false;
  private emitted: SseFrame[] = [];

  push(chunk: Uint8Array): void {
    if (this.finished) throw new Error("SSE parser is already finished");
    const text = this.decoder.decode(chunk, { stream: true });
    this.consume(text);
  }

  finish(): void {
    if (this.finished) return;
    this.finished = true;
    const text = this.decoder.decode();
    this.consume(text);
    if (this.pendingCarriageReturn) {
      this.pendingCarriageReturn = false;
      this.completeLine();
    }
    this.line = "";
  }

  drain(): SseFrame[] {
    const frames = this.emitted;
    this.emitted = [];
    return frames;
  }

  private consume(text: string): void {
    for (const character of text) {
      if (this.firstCharacter) {
        this.firstCharacter = false;
        if (character === "\uFEFF") {
          this.charge(3);
          continue;
        }
      }
      const bytes =
        character.charCodeAt(0) < 0x80
          ? 1
          : this.encoder.encode(character).length;
      if (this.pendingCarriageReturn) {
        if (character === "\n") {
          this.charge(1);
          this.pendingCarriageReturn = false;
          this.completeLine();
          continue;
        }
        this.pendingCarriageReturn = false;
        this.completeLine();
      }
      if (character === "\r") {
        this.charge(1);
        this.pendingCarriageReturn = true;
      } else if (character === "\n") {
        this.charge(1);
        this.completeLine();
      } else {
        this.charge(bytes);
        this.line += character;
      }
    }
  }

  private charge(bytes: number): void {
    this.frameBytes += bytes;
    if (this.frameBytes > MAX_SSE_FRAME_BYTES) {
      throw new RangeError(
        `SSE frame exceeds the ${MAX_SSE_FRAME_BYTES} byte limit`,
      );
    }
  }

  private completeLine(): void {
    const line = this.line;
    this.line = "";
    if (line === "") {
      const frame = this.dispatch();
      this.frameBytes = 0;
      if (frame !== undefined) this.emitted.push(frame);
      return;
    }
    this.processFieldLine(line);
  }

  private processFieldLine(line: string): void {
    if (line.startsWith(":")) return;
    const colon = line.indexOf(":");
    const field = colon === -1 ? line : line.slice(0, colon);
    let value = colon === -1 ? "" : line.slice(colon + 1);
    if (value.startsWith(" ")) value = value.slice(1);
    if (field === "event") {
      this.event = value;
    } else if (field === "data") {
      this.data.push(value);
    } else if (field === "id" && !value.includes("\u0000")) {
      this.id = value;
      this.idSeen = true;
    }
  }

  private dispatch(): SseFrame | undefined {
    if (this.data.length === 0) {
      this.resetFrameFields();
      return undefined;
    }
    const frame: SseFrame = {
      event: this.event === "" ? "message" : this.event,
      data: this.data.join("\n"),
    };
    if (this.idSeen) frame.id = this.id ?? "";
    this.resetFrameFields();
    return frame;
  }

  private resetFrameFields(): void {
    this.event = "";
    this.data = [];
    this.id = undefined;
    this.idSeen = false;
  }
}

const SSE_CANCELLED: unique symbol = Symbol("sse-cancelled");

class SseStream implements AsyncIterable<SseFrame>, AsyncIterator<SseFrame> {
  private reader: ReadableStreamDefaultReader<Uint8Array> | undefined =
    undefined;
  private parser: SseFrameParser | undefined = undefined;
  private pending: Array<{
    resolve: (result: IteratorResult<SseFrame>) => void;
    reject: (error: unknown) => void;
  }> = [];
  private queue: SseFrame[] = [];
  private started = false;
  private eof = false;
  private closed = false;
  private failure: unknown = undefined;
  private pumping = false;
  private readonly controller = new AbortController();
  private readonly cancelled: Promise<typeof SSE_CANCELLED>;
  private signalCancellation!: () => void;
  private readonly signal: AbortSignal | undefined;
  private abortListener: (() => void) | undefined = undefined;

  constructor(
    start: (signal: AbortSignal) => Promise<Response>,
    signal?: AbortSignal,
  ) {
    this.start = start;
    this.signal = signal;
    this.cancelled = new Promise((resolve) => {
      this.signalCancellation = () => resolve(SSE_CANCELLED);
    });
    if (signal !== undefined) {
      if (signal.aborted) {
        this.failure = this.abortError();
        this.closed = true;
      } else {
        this.abortListener = () => this.abort();
        signal.addEventListener("abort", this.abortListener, { once: true });
      }
    }
  }

  private readonly start: (signal: AbortSignal) => Promise<Response>;

  [Symbol.asyncIterator](): AsyncIterator<SseFrame> {
    return this;
  }

  next(): Promise<IteratorResult<SseFrame>> {
    if (this.queue.length > 0) {
      return Promise.resolve({ value: this.queue.shift()!, done: false });
    }
    if (this.failure !== undefined) {
      return Promise.reject(this.failure);
    }
    if (this.closed || (this.eof && this.queue.length === 0)) {
      return Promise.resolve({ done: true, value: undefined });
    }
    return new Promise((resolve, reject) => {
      this.pending.push({ resolve, reject });
      void this.pump();
    });
  }

  return(): Promise<IteratorResult<SseFrame>> {
    if (!this.closed) {
      this.closed = true;
      this.queue = [];
      this.finishCancellation();
      this.settleDone();
    }
    return Promise.resolve({ done: true, value: undefined });
  }

  throw(error?: unknown): Promise<IteratorResult<SseFrame>> {
    if (!this.closed) {
      this.closed = true;
      this.queue = [];
      this.failure = error ?? new Error("SSE iterator was aborted");
      this.finishCancellation();
      this.settleError(this.failure);
    }
    return Promise.reject(this.failure);
  }

  private abortError(): Error {
    return new DOMException(
      "The SSE stream aborted",
      "AbortError",
    ) as unknown as Error;
  }

  private abort(): void {
    if (this.closed || this.eof) return;
    const error = this.abortError();
    this.failure = error;
    this.closed = true;
    this.queue = [];
    this.finishCancellation();
    this.settleError(error);
  }

  private finishCancellation(): void {
    this.controller.abort();
    if (this.abortListener !== undefined && this.signal !== undefined) {
      this.signal.removeEventListener("abort", this.abortListener);
    }
    this.signalCancellation();
    if (this.reader !== undefined) {
      const reader = this.reader;
      void reader
        .cancel()
        .then(() => {
          try {
            reader.releaseLock();
          } catch {
            // The reader is already detached.
          }
        })
        .catch(() => {});
    }
  }

  private settleDone(): void {
    const pending = this.pending;
    this.pending = [];
    for (const waiter of pending) {
      waiter.resolve({ done: true, value: undefined });
    }
  }

  private settleError(error: unknown): void {
    const pending = this.pending;
    this.pending = [];
    for (const waiter of pending) {
      waiter.reject(error);
    }
  }

  private flush(): void {
    while (this.pending.length > 0 && this.queue.length > 0) {
      const waiter = this.pending.shift()!;
      waiter.resolve({ value: this.queue.shift()!, done: false });
    }
  }

  private async ensureReader(): Promise<
    ReadableStreamDefaultReader<Uint8Array>
  > {
    if (this.reader !== undefined) return this.reader;
    if (!this.started) {
      this.started = true;
      if (this.closed) throw this.failure ?? this.abortError();
      const response = await this.start(this.controller.signal);
      if (!response.ok) {
        const text = await response.text();
        let body: unknown = undefined;
        if (text.length > 0) {
          try {
            body = JSON.parse(text);
          } catch {
            body = text;
          }
        }
        throw new ApiError(response.status, body);
      }
      if (response.body === null) {
        throw new Error("SSE response has no body");
      }
      const contentType = response.headers.get("content-type") ?? "";
      const essence = contentType.split(";", 1)[0]!.trim().toLowerCase();
      if (essence !== "text/event-stream") {
        await response.body.cancel().catch(() => {});
        throw new Error(
          `SSE response has unsupported Content-Type: ${
            contentType || "(missing)"
          }`,
        );
      }
      this.reader = response.body.getReader();
      this.parser = new SseFrameParser();
    }
    if (this.reader === undefined) throw new Error("SSE reader unavailable");
    return this.reader;
  }

  private async readOrCancel(
    reader: ReadableStreamDefaultReader<Uint8Array>,
  ): Promise<ReadableStreamReadResult<Uint8Array> | typeof SSE_CANCELLED> {
    const readPromise = reader.read();
    readPromise.catch(() => {});
    const cancelled = this.cancelled.then(
      (): typeof SSE_CANCELLED => SSE_CANCELLED,
    );
    return await Promise.race<
      ReadableStreamReadResult<Uint8Array> | typeof SSE_CANCELLED
    >([readPromise, cancelled]);
  }

  private async pump(): Promise<void> {
    if (this.pumping) return;
    this.pumping = true;
    try {
      while (this.pending.length > 0) {
        if (this.closed) {
          this.settleDone();
          return;
        }
        if (this.failure !== undefined) {
          this.settleError(this.failure);
          return;
        }
        if (this.queue.length > 0) {
          this.flush();
          continue;
        }
        if (this.eof) {
          this.settleDone();
          return;
        }
        let reader: ReadableStreamDefaultReader<Uint8Array>;
        try {
          reader = await this.ensureReader();
        } catch (error) {
          if (this.closed) {
            this.settleDone();
          } else {
            this.closeOnError(error);
          }
          return;
        }
        if (this.closed) {
          void reader.cancel().catch(() => {});
          this.settleDone();
          return;
        }
        let result: ReadableStreamReadResult<Uint8Array> | typeof SSE_CANCELLED;
        try {
          result = await this.readOrCancel(reader);
        } catch (error) {
          if (this.closed) {
            this.settleDone();
          } else {
            this.closeOnError(error);
          }
          return;
        }
        if (result === SSE_CANCELLED) {
          this.settleDone();
          return;
        }
        try {
          if (result.done) {
            this.parser!.finish();
            this.eof = true;
          } else {
            this.parser!.push(result.value);
          }
        } catch (error) {
          const frames = this.parser!.drain();
          this.queue.push(...frames);
          this.flush();
          if (this.closed) {
            this.settleDone();
          } else {
            this.closeOnError(error);
          }
          return;
        }
        this.queue.push(...this.parser!.drain());
        this.flush();
        if (this.eof && this.queue.length === 0 && this.pending.length > 0) {
          this.settleDone();
          return;
        }
      }
    } finally {
      this.pumping = false;
    }
  }

  private closeOnError(error: unknown): void {
    if (this.failure === undefined) this.failure = error;
    this.closed = true;
    this.finishCancellation();
    if (this.pending.length > 0) {
      this.settleError(error);
    }
  }
}

