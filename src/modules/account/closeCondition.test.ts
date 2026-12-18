import { describe, expect, it } from "vitest";
import {
  ACCOUNT_CLOSE_CONDITION,
  closeConditionMet,
} from "./closeCondition";
import { selectHandleState } from "../main/SourceHandle";
import type { AccountStatus, JobProgress } from "./ipc";
import type { JobId, JobPhase } from "../jobs/store";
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

function appleAccount(overrides?: Partial<AccountStatus>): AccountStatus {
  return {
    source: { kind: "apple", label: "Apple Mail" },
    messageCount: 12400,
    access: "granted",
    mirrorPhase: "reading",
    extraction: null,
    embedding: null,
    ...overrides,
  };
}

const readyJobs = jobsStatus();

describe("closeConditionMet", () => {
  it("defaults to messages_read — the mirror pass or the import", () => {
    expect(ACCOUNT_CLOSE_CONDITION).toBe("messages_read");
    expect(
      closeConditionMet(ACCOUNT_CLOSE_CONDITION, {
        importDone: false,
        mirrorSync: job("mirror_sync", "running"),
        embedding: null,
      }),
    ).toBe(false);
    expect(
      closeConditionMet(ACCOUNT_CLOSE_CONDITION, {
        importDone: false,
        mirrorSync: job("mirror_sync", "done"),
        embedding: null,
      }),
    ).toBe(true);
    expect(
      closeConditionMet(ACCOUNT_CLOSE_CONDITION, {
        importDone: true,
        mirrorSync: job("mirror_sync", "running"),
        embedding: null,
      }),
    ).toBe(true);
  });

  it("holds for the index instead when the condition is index_complete", () => {
    expect(
      closeConditionMet("index_complete", {
        importDone: true,
        mirrorSync: job("mirror_sync", "done"),
        embedding: job("embedding_backfill", "running"),
      }),
    ).toBe(false);
    expect(
      closeConditionMet("index_complete", {
        importDone: true,
        mirrorSync: job("mirror_sync", "done"),
        embedding: job("embedding_backfill", "done"),
      }),
    ).toBe(true);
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
