import { describe, expect, it } from "vitest";
import { isPipelineBusy } from "../pipeline-status";
import { failedStatus, readyStatus, startingStatus } from "../mlx/fixtures";
import { storeStatus } from "../store/fixtures";
import { jobsStatus } from "../jobs/fixtures";
import { readyJobs } from "./source-handle-test-helpers";

describe("isPipelineBusy", () => {
  it("is busy during an import with everything else quiet", () => {
    expect(isPipelineBusy(true, readyStatus, storeStatus(), readyJobs)).toBe(
      true,
    );
  });

  it("is busy while a job runs", () => {
    const running = jobsStatus({
      extraction_backfill: {
        phase: "running",
        processed: 10,
        total: 100,
        updatedAtUnixMs: 1,
      },
    });
    expect(isPipelineBusy(false, readyStatus, storeStatus(), running)).toBe(
      true,
    );
  });

  it("is busy while the model has not reached ready or failed", () => {
    expect(isPipelineBusy(false, null, storeStatus(), readyJobs)).toBe(true);
    expect(isPipelineBusy(false, startingStatus, storeStatus(), readyJobs)).toBe(
      true,
    );
  });

  it("is at rest when ready with no import and no running job", () => {
    expect(isPipelineBusy(false, readyStatus, storeStatus(), readyJobs)).toBe(
      false,
    );
  });

  it("is not busy when only an error is recorded — the dot owns errors", () => {
    expect(
      isPipelineBusy(false, readyStatus, storeStatus({ lastError: "boom" }), readyJobs),
    ).toBe(false);
    expect(
      isPipelineBusy(false, failedStatus, storeStatus(), readyJobs),
    ).toBe(false);
  });

  it("is not busy when an error is recorded alongside a running job — the indicator stops for the dot", () => {
    const running = jobsStatus({
      extraction_backfill: {
        phase: "running",
        processed: 10,
        total: 100,
        updatedAtUnixMs: 1,
      },
    });
    expect(
      isPipelineBusy(false, readyStatus, storeStatus({ lastSyncError: "boom" }), running),
    ).toBe(false);
  });
});
