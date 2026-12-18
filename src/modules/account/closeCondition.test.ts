import { describe, expect, it } from "vitest";
import {
  ACCOUNT_CLOSE_CONDITION,
  closeConditionMet,
  progressFailed,
  progressFailure,
} from "./closeCondition";
import { selectHandleState } from "../main/SourceHandle";
import type { AccountStatus } from "./ipc";
import type { JobId, JobPhase, JobProgress } from "../jobs/store";
import { failedStatus, readyStatus, startingStatus } from "../mlx/fixtures";
import { storeStatus } from "../store/fixtures";
import { jobsStatus } from "../jobs/fixtures";
import {
  errorIngest,
  needsPermissionIngest,
  readingIngest,
} from "../ingest/fixtures";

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

function appleAccount(overrides?: Partial<AccountStatus>): AccountStatus {
  return {
    source: { kind: "apple", label: "Apple Mail" },
    messageCount: 12400,
    access: "granted",
    mirrorPhase: "reading",
    ...overrides,
  };
}

const readyJobs = jobsStatus();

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

describe("selectHandleState", () => {
  it("returns nothing without an active source — the dialog blocks instead", () => {
    expect(selectHandleState(null, null, null, null, null)).toBeNull();
    expect(selectHandleState(appleAccount({ source: null }), null, null, null, null)).toBeNull();
  });

  it("labels the source with its live message count", () => {
    expect(selectHandleState(appleAccount(), readingIngest(), readyStatus, storeStatus(), readyJobs)).toEqual({
      label: "Apple Mail - 11,732 messages",
      trailing: null,
    });
    expect(
      selectHandleState(
        appleAccount({ source: { kind: "mbox", label: "Archive" }, messageCount: 2000 }),
        readingIngest(),
        readyStatus,
        storeStatus(),
        readyJobs,
      ),
    ).toEqual({ label: "Archive - 2,000 messages", trailing: null });
  });

  it("keeps the lifecycle state visible while the model starts", () => {
    expect(selectHandleState(appleAccount(), null, startingStatus, null, null)).toEqual({
      label: "Apple Mail - 12,400 messages",
      trailing: "Starting...",
    });
  });

  it("names the failure mode instead of tinting a dot", () => {
    expect(
      selectHandleState(appleAccount(), null, failedStatus, null, null),
    ).toEqual({
      label: "Apple Mail - 12,400 messages",
      trailing: "Model error - open for details",
    });
    expect(
      selectHandleState(
        appleAccount(),
        null,
        readyStatus,
        storeStatus({ lastSyncError: "boom" }),
        readyJobs,
      ),
    ).toEqual({ label: "Apple Mail - 12,400 messages", trailing: "Sync error - open for details" });
    expect(
      selectHandleState(
        appleAccount(),
        null,
        readyStatus,
        storeStatus({ lastError: "boom" }),
        jobsStatus({ extraction_backfill: { phase: "error" } }),
      ),
    ).toEqual({ label: "Apple Mail - 12,400 messages", trailing: "Sync error - open for details" });
    expect(
      selectHandleState(appleAccount(), errorIngest("inbox gone"), readyStatus, storeStatus(), readyJobs),
    ).toEqual({ label: "Apple Mail - 12,400 messages", trailing: "Sync error - open for details" });
    expect(
      selectHandleState(appleAccount(), needsPermissionIngest(), readyStatus, storeStatus(), readyJobs),
    ).toEqual({ label: "Apple Mail - 12,400 messages", trailing: "Full Disk Access needed" });
  });

  it("shows the quiet index percentage while the semantic index runs", () => {
    expect(
      selectHandleState(
        appleAccount(),
        null,
        readyStatus,
        storeStatus(),
        jobsStatus({ embedding_backfill: { phase: "running", processed: 4500, total: 10000 } }),
      ),
    ).toEqual({ label: "Apple Mail - 12,400 messages", trailing: "Index 45%" });
  });
});
