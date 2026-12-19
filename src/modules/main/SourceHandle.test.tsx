import { describe, expect, it } from "vitest";
import { selectHandleState } from "./SourceHandle";
import { appleAccount, mboxAccount, noSourceAccount } from "../account/fixtures";
import { failedStatus, readyStatus, startingStatus } from "../mlx/fixtures";
import { storeStatus } from "../store/fixtures";
import { jobsStatus } from "../jobs/fixtures";
import {
  errorIngest,
  needsPermissionIngest,
  readingIngest,
} from "../ingest/fixtures";

const readyJobs = jobsStatus();

describe("selectHandleState", () => {
  it("returns nothing without an active source — the dialog blocks instead", () => {
    expect(selectHandleState(null, null, null, null, null)).toBeNull();
    expect(selectHandleState(noSourceAccount(), null, null, null, null)).toBeNull();
    expect(selectHandleState(appleAccount({ source: null }), null, null, null, null)).toBeNull();
  });

  it("labels the source with its live message count", () => {
    expect(selectHandleState(appleAccount(), readingIngest(), readyStatus, storeStatus(), readyJobs)).toEqual({
      label: "Apple Mail - 11,732 messages",
      trailing: null,
    });
    expect(
      selectHandleState(
        mboxAccount("Archive", { messageCount: 2000 }),
        readingIngest(),
        readyStatus,
        storeStatus(),
        readyJobs,
      ),
    ).toEqual({ label: "Archive - 2,000 messages", trailing: null });
  });

  it("shows the mirrored message count on the handle", () => {
    expect(selectHandleState(appleAccount(), readingIngest({ messageCount: 12400 }), readyStatus, storeStatus(), readyJobs)).toEqual({
      label: "Apple Mail - 12,400 messages",
      trailing: null,
    });
  });

  it("keeps the lifecycle state visible while the model starts", () => {
    expect(selectHandleState(appleAccount(), null, startingStatus, null, null)).toEqual({
      label: "Apple Mail - 12,400 messages",
      trailing: "Starting...",
    });
  });

  it("reports the lifecycle state until the model is ready", () => {
    expect(selectHandleState(appleAccount(), null, null, null, null)).toEqual({
      label: "Apple Mail - 12,400 messages",
      trailing: "Starting...",
    });
    expect(selectHandleState(appleAccount(), null, failedStatus, null, null)).toEqual({
      label: "Apple Mail - 12,400 messages",
      trailing: "Model error - open for details",
    });
  });

  it("names the failure mode instead of tinting a dot", () => {
    expect(
      selectHandleState(appleAccount(), null, readyStatus, storeStatus({ lastSyncError: "boom" }), readyJobs),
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

  it("surfaces sync errors as state text instead of a tinted dot", () => {
    expect(
      selectHandleState(
        appleAccount(),
        readingIngest({ messageCount: 5 }),
        readyStatus,
        storeStatus({ messages: 5 }),
        jobsStatus({ mirror_sync: { phase: "error" } }),
      ),
    ).toEqual({
      label: "Apple Mail - 5 messages",
      trailing: "Sync error - open for details",
    });
    expect(
      selectHandleState(
        appleAccount(),
        readingIngest({ messageCount: 5 }),
        readyStatus,
        storeStatus({ messages: 5, lastSyncError: "boom" }),
        readyJobs,
      ),
    ).toEqual({
      label: "Apple Mail - 5 messages",
      trailing: "Sync error - open for details",
    });
    expect(
      selectHandleState(
        appleAccount(),
        readingIngest({ messageCount: 5 }),
        readyStatus,
        storeStatus({ messages: 5, lastError: "boom" }),
        readyJobs,
      ),
    ).toEqual({
      label: "Apple Mail - 5 messages",
      trailing: "Sync error - open for details",
    });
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

  it("labels an mbox source by its file", () => {
    expect(
      selectHandleState(mboxAccount("Archive", { messageCount: 2000 }), null, readyStatus, storeStatus(), readyJobs),
    ).toEqual({ label: "Archive - 2,000 messages", trailing: null });
  });
});
