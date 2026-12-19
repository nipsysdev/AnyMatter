import { describe, expect, it } from "vitest";
import {
  ACCOUNT_CLOSE_CONDITION,
  closeConditionMet,
  progressFailed,
  progressFailure,
} from "./closeCondition";
import type { JobId, JobPhase, JobProgress } from "../jobs/store";

function job(id: JobId, phase: JobPhase): JobProgress {
  return { id, phase, processed: 0, total: 0, updatedAtUnixMs: 0 };
}

function closeInput(
  overrides?: Partial<Parameters<typeof closeConditionMet>[1]>,
): Parameters<typeof closeConditionMet>[1] {
  return {
    importDone: false,
    mirrorSync: null,
    embedding: null,
    ingestPhase: null,
    ingestMessageCount: null,
    ...overrides,
  };
}

describe("closeConditionMet", () => {
  it("defaults to messages_read — the mirror pass or the import", () => {
    expect(ACCOUNT_CLOSE_CONDITION).toBe("messages_read");
    expect(
      closeConditionMet(
        ACCOUNT_CLOSE_CONDITION,
        closeInput({ mirrorSync: job("mirror_sync", "running") }),
      ),
    ).toBe(false);
    expect(
      closeConditionMet(
        ACCOUNT_CLOSE_CONDITION,
        closeInput({ mirrorSync: job("mirror_sync", "done") }),
      ),
    ).toBe(true);
    expect(
      closeConditionMet(
        ACCOUNT_CLOSE_CONDITION,
        closeInput({
          importDone: true,
          mirrorSync: job("mirror_sync", "running"),
        }),
      ),
    ).toBe(true);
  });

  it("treats an empty Apple Mail mailbox as read once its first status arrived", () => {
    expect(
      closeConditionMet(
        ACCOUNT_CLOSE_CONDITION,
        closeInput({ ingestPhase: "reading", ingestMessageCount: 0 }),
      ),
    ).toBe(true);
    expect(
      closeConditionMet(
        ACCOUNT_CLOSE_CONDITION,
        closeInput({ ingestPhase: "reading", ingestMessageCount: 12 }),
      ),
    ).toBe(false);
    expect(
      closeConditionMet(
        ACCOUNT_CLOSE_CONDITION,
        closeInput({ ingestPhase: "reading", ingestMessageCount: null }),
      ),
    ).toBe(false);
    expect(
      closeConditionMet(
        ACCOUNT_CLOSE_CONDITION,
        closeInput({ ingestPhase: null, ingestMessageCount: 0 }),
      ),
    ).toBe(false);
    expect(
      closeConditionMet(
        ACCOUNT_CLOSE_CONDITION,
        closeInput({ ingestPhase: "off", ingestMessageCount: 0 }),
      ),
    ).toBe(false);
  });

  it("holds for the index instead when the condition is index_complete", () => {
    expect(
      closeConditionMet(
        "index_complete",
        closeInput({
          importDone: true,
          mirrorSync: job("mirror_sync", "done"),
          embedding: job("embedding_backfill", "running"),
        }),
      ),
    ).toBe(false);
    expect(
      closeConditionMet(
        "index_complete",
        closeInput({
          importDone: true,
          mirrorSync: job("mirror_sync", "done"),
          embedding: job("embedding_backfill", "done"),
        }),
      ),
    ).toBe(true);
  });
});

describe("progressFailed", () => {
  it("fails on a mirror_sync error", () => {
    expect(
      progressFailed(
        closeInput({ mirrorSync: job("mirror_sync", "error") }),
      ),
    ).toBe(true);
    expect(
      progressFailed(
        closeInput({ mirrorSync: job("mirror_sync", "running") }),
      ),
    ).toBe(false);
    expect(progressFailed(closeInput())).toBe(false);
  });

  it("fails on ingest phases that cannot recover on their own", () => {
    expect(
      progressFailed(closeInput({ ingestPhase: "error" })),
    ).toBe(true);
    expect(
      progressFailed(closeInput({ ingestPhase: "needs_permission" })),
    ).toBe(true);
    expect(
      progressFailed(closeInput({ ingestPhase: "unavailable" })),
    ).toBe(true);
    expect(
      progressFailed(closeInput({ ingestPhase: "reading" })),
    ).toBe(false);
    expect(
      progressFailed(closeInput({ ingestPhase: "off" })),
    ).toBe(false);
  });

  it("names the cause so the dialog can title it", () => {
    expect(
      progressFailure(closeInput({ mirrorSync: job("mirror_sync", "error") })),
    ).toEqual({ kind: "mirror_sync_failed" });
    expect(progressFailure(closeInput({ ingestPhase: "error" }))).toEqual({
      kind: "ingest_failed",
      phase: "error",
    });
    expect(progressFailure(closeInput())).toBeNull();
  });
});
