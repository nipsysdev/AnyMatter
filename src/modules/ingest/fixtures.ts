import type { IngestStatus } from "./store";

export const EXPECTED_COUNTS_LABEL =
  "11732 messages · 11 mailboxes · 11119 conversations";

export function offIngest(): IngestStatus {
  return {
    started: false,
    phase: "off",
    detail: "",
    messageCount: 0,
    mailboxCount: 0,
    conversationCount: 0,
    addressCount: 0,
    lastSyncUnixMs: 0,
  };
}

export function needsPermissionIngest(): IngestStatus {
  return { ...offIngest(), phase: "needs_permission" };
}

export function unavailableIngest(detail: string): IngestStatus {
  return { ...offIngest(), phase: "unavailable", detail };
}

export function errorIngest(detail: string): IngestStatus {
  return { ...offIngest(), phase: "error", detail };
}

export function readingIngest(overrides?: Partial<IngestStatus>): IngestStatus {
  return {
    started: true,
    phase: "reading",
    detail: "",
    messageCount: 11732,
    mailboxCount: 11,
    conversationCount: 11119,
    addressCount: 947,
    lastSyncUnixMs: 1787875200000,
    ...overrides,
  };
}
