import { describe, expect, it } from "vitest";
import { selectHandleState } from "./SourceHandle";
import {
  mboxAccount,
  mboxSource,
  noSourceAccount,
} from "../account/fixtures";
import { failedStatus, readyStatus, startingStatus } from "../mlx/fixtures";
import { storeStatus } from "../store/fixtures";
import { jobsStatus } from "../jobs/fixtures";
import { owner, readyJobs, T0 } from "./source-handle-test-helpers";

describe("selectHandleState", () => {
  it("returns nothing without an active source — the dialog blocks instead", () => {
    expect(selectHandleState(null, false, null, null, null)).toBeNull();
    expect(selectHandleState(noSourceAccount(), false, null, null, null)).toBeNull();
    expect(
      selectHandleState(mboxAccount("Archive", { source: null }), false, null, null, null),
    ).toBeNull();
  });

  it("shows the owner's email address alone when ready", () => {
    expect(
      selectHandleState(
        mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
        false,
        readyStatus,
        storeStatus(),
        readyJobs,
      ),
    ).toEqual({ label: owner, indicator: null });
  });

  it("falls back to the file label on a source with no derived address", () => {
    expect(
      selectHandleState(mboxAccount("Archive.mbox"), false, readyStatus, storeStatus(), readyJobs),
    ).toEqual({ label: "Archive.mbox", indicator: null });
  });

  it("shows a spinner while an import runs", () => {
    expect(
      selectHandleState(
        mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
        true,
        readyStatus,
        storeStatus(),
        readyJobs,
      ),
    ).toEqual({ label: owner, indicator: { kind: "spinner" } });
  });

  it("shows the error dot for a model failure or a sync error", () => {
    expect(
      selectHandleState(
        mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
        false,
        failedStatus,
        storeStatus(),
        readyJobs,
      ),
    ).toEqual({ label: owner, indicator: { kind: "error" } });
    expect(
      selectHandleState(
        mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
        false,
        readyStatus,
        storeStatus({ lastSyncError: "boom" }),
        readyJobs,
      ),
    ).toEqual({ label: owner, indicator: { kind: "error" } });
    expect(
      selectHandleState(
        mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
        false,
        readyStatus,
        storeStatus(),
        jobsStatus({ extraction_backfill: { phase: "error" } }),
      ),
    ).toEqual({ label: owner, indicator: { kind: "error" } });
  });

  it("shows a thin progress bar with the index percentage", () => {
    expect(
      selectHandleState(
        mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
        false,
        readyStatus,
        storeStatus(),
        jobsStatus({ embedding_backfill: { phase: "running", processed: 4500, total: 10000 } }),
      ),
    ).toEqual({ label: owner, indicator: { kind: "progress", percent: 45 } });
  });

  it("shows a spinner while the model starts or its status has not arrived", () => {
    expect(
      selectHandleState(
        mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
        false,
        startingStatus,
        null,
        null,
      ),
    ).toEqual({ label: owner, indicator: { kind: "spinner" } });
    expect(
      selectHandleState(
        mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
        false,
        null,
        null,
        null,
      ),
    ).toEqual({ label: owner, indicator: { kind: "spinner" } });
  });

  it("shows a spinner for a running job with no known total", () => {
    expect(
      selectHandleState(
        mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
        false,
        readyStatus,
        storeStatus(),
        jobsStatus({
          extraction_backfill: {
            phase: "running",
            processed: 120,
            total: 0,
            updatedAtUnixMs: T0,
          },
        }),
      ),
    ).toEqual({ label: owner, indicator: { kind: "spinner" } });
  });

  it("lets the error dot win over other processing signals", () => {
    expect(
      selectHandleState(
        mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
        false,
        startingStatus,
        storeStatus({ lastSyncError: "boom" }),
        jobsStatus({
          extraction_backfill: {
            phase: "running",
            processed: 120,
            total: 31_000,
            updatedAtUnixMs: T0,
          },
        }),
      ),
    ).toEqual({ label: owner, indicator: { kind: "error" } });
  });

  it("lets an import outrank a recorded error", () => {
    expect(
      selectHandleState(
        mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
        true,
        failedStatus,
        storeStatus({ lastSyncError: "boom" }),
        readyJobs,
      ),
    ).toEqual({ label: owner, indicator: { kind: "spinner" } });
  });
});
