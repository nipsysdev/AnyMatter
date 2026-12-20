import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import SourceHandle, {
  selectHandleState,
  selectPopoverStatus,
} from "./SourceHandle";
import { mboxAccount, noSourceAccount } from "../account/fixtures";
import { $accountDialog, $accountStatus } from "../account/store";
import { failedStatus, readyStatus, startingStatus } from "../mlx/fixtures";
import { $mlxStatus } from "../mlx/store";
import { storeStatus } from "../store/fixtures";
import { $storeStatus } from "../store/store";
import { jobsStatus } from "../jobs/fixtures";
import { $jobs } from "../jobs/store";
import { STALL_AFTER_MS, type ProgressSample } from "../jobs/eta";

const readyJobs = jobsStatus();

// Fake-clock base for the popover tests: every ETA assertion below is
// anchored to this instant through vi.setSystemTime.
const T0 = 1_700_000_000_000;

beforeEach(() => {
  $accountStatus.set(null);
  $accountDialog.set(null);
  $mlxStatus.set(null);
  $storeStatus.set(null);
  $jobs.set(null);
});

afterEach(() => {
  vi.useRealTimers();
});

function useFakeClock() {
  vi.useFakeTimers({
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
  });
  vi.setSystemTime(T0);
}

function setRunningJob(processed: number, atMs: number): void {
  vi.setSystemTime(atMs);
  act(() => {
    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed,
          total: 31_000,
          updatedAtUnixMs: atMs,
        },
      }),
    );
  });
}

function setHealthy(): void {
  $accountStatus.set(mboxAccount("Archive"));
  $mlxStatus.set(readyStatus);
  $storeStatus.set(storeStatus());
}

function openPopover(): HTMLElement {
  fireEvent.click(screen.getByRole("button"));
  return screen.getByRole("dialog");
}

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

describe("SourceHandle popover", () => {
  it("opens the status popover on click instead of the account dialog", () => {
    setHealthy();
    $jobs.set(readyJobs);
    render(<SourceHandle />);

    const dialog = openPopover();
    expect(within(dialog).getByText("Archive - 12,400 messages")).toBeDefined();
    expect(within(dialog).getByText("Up to date")).toBeDefined();
    expect($accountDialog.get()).toBeNull();
  });

  it("surfaces error states as the popover's status line", () => {
    setHealthy();
    $mlxStatus.set(startingStatus);
    render(<SourceHandle />);
    expect(within(openPopover()).getByText("Starting...")).toBeDefined();
  });

  it("surfaces a sync error even while a job still runs", () => {
    setHealthy();
    $storeStatus.set(storeStatus({ lastSyncError: "boom" }));
    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed: 100,
          total: 31_000,
          updatedAtUnixMs: T0,
        },
      }),
    );
    render(<SourceHandle />);
    expect(within(openPopover()).getByText("Sync error")).toBeDefined();
  });

  it("shows the estimating state with no ETA while samples are thin", () => {
    useFakeClock();
    setHealthy();
    setRunningJob(1_000, T0);
    render(<SourceHandle />);

    expect(
      within(openPopover()).getByText("Reading 1,000 of 31,000 — estimating…"),
    ).toBeDefined();
  });

  it("shows a stable ETA once the job has enough momentum", () => {
    useFakeClock();
    setHealthy();
    setRunningJob(1_000, T0);
    render(<SourceHandle />);
    setRunningJob(2_000, T0 + 30_000);
    setRunningJob(3_000, T0 + 60_000);

    expect(
      within(openPopover()).getByText(
        "Reading 3,000 of 31,000 — about 14 minutes left",
      ),
    ).toBeDefined();
  });

  it("falls back to the plain count when the job stalls", () => {
    useFakeClock();
    setHealthy();
    setRunningJob(1_000, T0);
    render(<SourceHandle />);
    setRunningJob(2_000, T0 + 30_000);
    setRunningJob(3_000, T0 + 60_000);
    const dialog = openPopover();
    expect(
      within(dialog).getByText(
        "Reading 3,000 of 31,000 — about 14 minutes left",
      ),
    ).toBeDefined();

    act(() => {
      vi.advanceTimersByTime(STALL_AFTER_MS + 2_000);
    });
    expect(
      within(screen.getByRole("dialog")).getByText("Reading 3,000 of 31,000"),
    ).toBeDefined();
    expect(
      within(screen.getByRole("dialog")).queryByText(/minutes left/),
    ).toBeNull();
  });
});
