import { describe, expect, it } from "vitest";
import { selectPopoverStatus } from "../pipeline-status";
import { failedStatus, readyStatus, startingStatus } from "../mlx/fixtures";
import { storeStatus } from "../store/fixtures";
import { jobsStatus } from "../jobs/fixtures";
import { STALL_AFTER_MS, type ProgressSample } from "../jobs/eta";
import { readyJobs, T0 } from "./source-handle-test-helpers";

describe("selectPopoverStatus", () => {
  const movingSamples: ProgressSample[] = [
    { processed: 1_000, total: 31_000, atMs: T0 },
    { processed: 2_000, total: 31_000, atMs: T0 + 30_000 },
    { processed: 3_000, total: 31_000, atMs: T0 + 60_000 },
  ];

  it("surfaces the lifecycle state while the model starts", () => {
    expect(selectPopoverStatus(null, null, null, [], T0)).toEqual({
      kind: "starting",
      text: "Starting...",
    });
    expect(selectPopoverStatus(startingStatus, null, null, [], T0)).toEqual({
      kind: "starting",
      text: "Starting...",
    });
  });

  it("surfaces a model failure", () => {
    expect(selectPopoverStatus(failedStatus, null, null, [], T0)).toEqual({
      kind: "model-error",
      text: "Model error",
    });
  });

  it("surfaces a sync error from the store or a job", () => {
    expect(
      selectPopoverStatus(readyStatus, storeStatus({ lastSyncError: "boom" }), null, [], T0),
    ).toEqual({ kind: "sync-error", text: "Sync error" });
    expect(
      selectPopoverStatus(
        readyStatus,
        storeStatus({ lastError: "boom" }),
        null,
        [],
        T0,
      ),
    ).toEqual({ kind: "sync-error", text: "Sync error" });
    expect(
      selectPopoverStatus(
        readyStatus,
        storeStatus(),
        jobsStatus({ extraction_backfill: { phase: "error" } }),
        [],
        T0,
      ),
    ).toEqual({ kind: "sync-error", text: "Sync error" });
  });

  it("lets a sync error outrank live progress", () => {
    const status = selectPopoverStatus(
      readyStatus,
      storeStatus({ lastError: "boom" }),
      jobsStatus({
        extraction_backfill: { phase: "running", processed: 1, total: 2 },
      }),
      movingSamples,
      T0 + 60_000,
    );
    expect(status).toEqual({ kind: "sync-error", text: "Sync error" });
  });

  it("narrates a running import with a stable ETA", () => {
    const status = selectPopoverStatus(
      readyStatus,
      storeStatus(),
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed: 3_000,
          total: 31_000,
          updatedAtUnixMs: T0 + 60_000,
        },
      }),
      movingSamples,
      T0 + 60_000,
    );
    expect(status).toEqual({
      kind: "progress",
      text: "Reading 3,000 of 31,000 — about 14 minutes left",
    });
  });

  it("narrates the semantic index job with its own verb", () => {
    const status = selectPopoverStatus(
      readyStatus,
      storeStatus(),
      jobsStatus({
        embedding_backfill: {
          phase: "fetching_model",
          processed: 500,
          total: 1_000,
          updatedAtUnixMs: T0,
        },
      }),
      [{ processed: 500, total: 1_000, atMs: T0 }],
      T0,
    );
    expect(status).toEqual({
      kind: "progress",
      text: "Indexing 500 of 1,000 — estimating…",
    });
  });

  it("renders the plain progress line while no samples exist — estimating needs something to estimate from", () => {
    const status = selectPopoverStatus(
      readyStatus,
      storeStatus(),
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed: 3_000,
          total: 31_000,
          updatedAtUnixMs: T0,
        },
      }),
      [],
      T0,
    );
    expect(status).toEqual({
      kind: "progress",
      text: "Reading 3,000 of 31,000",
    });
  });

  it("keeps narrating without an ETA until the rate is trustworthy", () => {
    const status = selectPopoverStatus(
      readyStatus,
      storeStatus(),
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed: 1_000,
          total: 31_000,
          updatedAtUnixMs: T0,
        },
      }),
      [{ processed: 1_000, total: 31_000, atMs: T0 }],
      T0,
    );
    expect(status).toEqual({
      kind: "progress",
      text: "Reading 1,000 of 31,000 — estimating…",
    });
  });

  it("drops the ETA on a stall instead of freezing it", () => {
    const status = selectPopoverStatus(
      readyStatus,
      storeStatus(),
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed: 3_000,
          total: 31_000,
          updatedAtUnixMs: T0 + 60_000,
        },
      }),
      movingSamples,
      T0 + 60_000 + STALL_AFTER_MS + 1,
    );
    expect(status).toEqual({
      kind: "progress",
      text: "Reading 3,000 of 31,000",
    });
  });

  it("shows the plain all-good line when idle and healthy", () => {
    expect(selectPopoverStatus(readyStatus, storeStatus(), readyJobs, [], T0)).toEqual({
      kind: "up-to-date",
      text: "Up to date",
    });
  });
});
