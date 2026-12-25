import { describe, expect, it } from "vitest";
import { selectHandleState } from "./SourceHandle";
import { mboxAccount, noSourceAccount } from "../account/account-test-fixtures";
import { failedStatus, readyStatus, startingStatus } from "../mlx/fixtures";
import { storeStatus } from "../store/fixtures";
import { jobsStatus } from "../jobs/fixtures";

const readyJobs = jobsStatus();

describe("selectHandleState", () => {
  it("returns nothing without an active source — the dialog blocks instead", () => {
    expect(selectHandleState(null, null, null, null)).toBeNull();
    expect(selectHandleState(noSourceAccount(), null, null, null)).toBeNull();
    expect(
      selectHandleState(mboxAccount("Archive", { source: null }), null, null, null),
    ).toBeNull();
  });

  it("labels the source with its message count", () => {
    expect(selectHandleState(mboxAccount("Archive"), readyStatus, storeStatus(), readyJobs)).toEqual({
      label: "Archive - 12,400 messages",
      trailing: null,
    });
    expect(
      selectHandleState(
        mboxAccount("Archive", { messageCount: 2000 }),
        readyStatus,
        storeStatus(),
        readyJobs,
      ),
    ).toEqual({ label: "Archive - 2,000 messages", trailing: null });
  });

  it("keeps the lifecycle state visible while the model starts", () => {
    expect(selectHandleState(mboxAccount("Archive"), startingStatus, null, null)).toEqual({
      label: "Archive - 12,400 messages",
      trailing: "Starting...",
    });
  });

  it("reports the lifecycle state until the model is ready", () => {
    expect(selectHandleState(mboxAccount("Archive"), null, null, null)).toEqual({
      label: "Archive - 12,400 messages",
      trailing: "Starting...",
    });
    expect(selectHandleState(mboxAccount("Archive"), failedStatus, null, null)).toEqual({
      label: "Archive - 12,400 messages",
      trailing: "Model error - open for details",
    });
  });

  it("names the failure mode instead of tinting a dot", () => {
    expect(
      selectHandleState(mboxAccount("Archive"), readyStatus, storeStatus({ lastSyncError: "boom" }), readyJobs),
    ).toEqual({ label: "Archive - 12,400 messages", trailing: "Sync error - open for details" });
    expect(
      selectHandleState(
        mboxAccount("Archive"),
        readyStatus,
        storeStatus({ lastError: "boom" }),
        jobsStatus({ extraction_backfill: { phase: "error" } }),
      ),
    ).toEqual({ label: "Archive - 12,400 messages", trailing: "Sync error - open for details" });
  });

  it("shows the quiet index percentage while the semantic index runs", () => {
    expect(
      selectHandleState(
        mboxAccount("Archive"),
        readyStatus,
        storeStatus(),
        jobsStatus({ embedding_backfill: { phase: "running", processed: 4500, total: 10000 } }),
      ),
    ).toEqual({ label: "Archive - 12,400 messages", trailing: "Index 45%" });
  });

  it("labels an mbox source by its file", () => {
    expect(
      selectHandleState(mboxAccount("Archive", { messageCount: 2000 }), readyStatus, storeStatus(), readyJobs),
    ).toEqual({ label: "Archive - 2,000 messages", trailing: null });
  });
});
