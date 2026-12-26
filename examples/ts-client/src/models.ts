import type { ListThreadsResult, Thread } from "../generated/ts-client/index.js";

/**
 * Typed fixtures for the declared `Thread` model. `tsc --noEmit` proves the
 * generated declaration has the declared fields, optional/nullable
 * distinctions, and closed-object behavior.
 */
export function readyThread(): Thread {
  return {
    id: "00000000-0000-4000-8000-000000000001",
    source: "gmail",
    source_id: "message-1",
    title: null,
    status: "active",
    participants: [
      {
        id: "00000000-0000-4000-8000-000000000002",
        source: "gmail",
        source_id: "contact-1",
        display_name: "Shiv",
        metadata: {},
      },
    ],
    last_message_at: "2026-12-26T00:00:00Z",
    metadata: { unread: true },
  };
}

/** `ListThreadsResult` resolves to the declared `ThreadList` array model. */
export function readyThreadList(): ListThreadsResult {
  return [readyThread()];
}

export const threadWithExtraField: Thread = {
  id: "00000000-0000-4000-8000-000000000001",
  source: "gmail",
  source_id: "message-1",
  title: null,
  status: "active",
  participants: [],
  last_message_at: "2026-12-26T00:00:00Z",
  metadata: {},
  // @ts-expect-error -- a closed declared model must reject an undeclared field.
  unexpected: true,
};
