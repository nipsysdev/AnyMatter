import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import SourceHandle, { selectHandleState } from "./SourceHandle";
import { isPipelineBusy, selectPopoverStatus } from "../pipeline-status";
import {
  mboxAccount,
  mboxSource,
  noSourceAccount,
} from "../account/fixtures";
import { $accountDialog, $accountStatus, $importing } from "../account/store";
import { failedStatus, readyStatus, startingStatus } from "../mlx/fixtures";
import { $mlxStatus } from "../mlx/store";
import { storeStatus } from "../store/fixtures";
import { $storeStatus } from "../store/store";
import { jobsStatus } from "../jobs/fixtures";
import { $jobs } from "../jobs/store";
import { STALL_AFTER_MS, type ProgressSample } from "../jobs/eta";

const readyJobs = jobsStatus();
const owner = "sarah.chen@northlightstudio.example";

// Fake-clock base for the popover tests: every ETA assertion below is
// anchored to this instant through vi.setSystemTime.
const T0 = 1_700_000_000_000;

beforeEach(() => {
  $accountStatus.set(null);
  $accountDialog.set(null);
  $importing.set(false);
  $mlxStatus.set(null);
  $storeStatus.set(null);
  $jobs.set(null);
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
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
  $accountStatus.set(mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }));
  $mlxStatus.set(readyStatus);
  $storeStatus.set(storeStatus());
}

function openPopover(): HTMLElement {
  fireEvent.click(screen.getByRole("button"));
  return screen.getByRole("dialog");
}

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

describe("SourceHandle popover", () => {
  it("shows the owner's address in the header alone when idle — the popover omits it", () => {
    setHealthy();
    $jobs.set(readyJobs);
    render(<SourceHandle />);

    expect(screen.getByRole("button").textContent).toBe(owner);
    expect(screen.queryByText(/Archive\.mbox/)).toBeNull();
    const dialog = openPopover();
    expect(within(dialog).queryByText(owner)).toBeNull();
    expect(within(dialog).getByText("Up to date")).toBeDefined();
    expect(dialog.textContent).toBe("Up to date");
    expect($accountDialog.get()).toBeNull();
  });

  it("renders content lines only — no title element", () => {
    setHealthy();
    $jobs.set(readyJobs);
    render(<SourceHandle />);

    const dialog = openPopover();
    expect(within(dialog).getByText("Up to date")).toBeDefined();
    expect(dialog.textContent).toBe("Up to date");
  });

  it("falls back to the file label in the header when no address was derived", () => {
    $accountStatus.set(mboxAccount("Archive.mbox"));
    $mlxStatus.set(readyStatus);
    $storeStatus.set(storeStatus());
    $jobs.set(readyJobs);
    render(<SourceHandle />);

    expect(screen.getByRole("button").textContent).toBe("Archive.mbox");
    const dialog = openPopover();
    expect(within(dialog).queryByText("Archive.mbox")).toBeNull();
    expect(within(dialog).getByText("Up to date")).toBeDefined();
  });

  it("shows an indicator-only header while an import runs — the popover carries the address", () => {
    setHealthy();
    $jobs.set(readyJobs);
    act(() => {
      $importing.set(true);
    });
    const { container } = render(<SourceHandle />);

    // eslint-disable-next-line testing-library/no-container, testing-library/no-node-access
    expect(container.querySelector(".source-handle-spinner")).not.toBeNull();
    expect(screen.queryByText(owner)).toBeNull();
    const dialog = openPopover();
    expect(within(dialog).getByText(owner)).toBeDefined();
    expect(within(dialog).getByText("Up to date")).toBeDefined();
  });

  it("keeps the loader through the import-to-jobs handoff — the address only at rest", () => {
    useFakeClock();
    setHealthy();
    // Both backfill slots pristine: the import command answered but
    // no loop has reported yet.
    $jobs.set(jobsStatus());
    act(() => {
      $importing.set(true);
    });
    const { container } = render(<SourceHandle />);

    // eslint-disable-next-line testing-library/no-container, testing-library/no-node-access
    expect(container.querySelector(".source-handle-spinner")).not.toBeNull();
    expect(screen.queryByText(owner)).toBeNull();

    // First reports from both loops: the running-job loader takes
    // over seamlessly — the address still stays out of the header.
    act(() => {
      $jobs.set(
        jobsStatus({
          extraction_backfill: {
            phase: "running",
            processed: 100,
            total: 31_000,
            updatedAtUnixMs: T0 + 1,
          },
          embedding_backfill: {
            phase: "running",
            processed: 0,
            total: 31_000,
            updatedAtUnixMs: T0 + 1,
          },
        }),
      );
    });
    // eslint-disable-next-line testing-library/no-container, testing-library/no-node-access
    expect(container.querySelector(".source-handle-progress")).not.toBeNull();
    expect(screen.queryByText(owner)).toBeNull();

    // Both sweeps done — and only now the header shows the address.
    act(() => {
      $jobs.set(
        jobsStatus({
          extraction_backfill: {
            phase: "done",
            processed: 31_000,
            total: 31_000,
            updatedAtUnixMs: T0 + 2,
          },
          embedding_backfill: {
            phase: "done",
            processed: 31_000,
            total: 31_000,
            updatedAtUnixMs: T0 + 2,
          },
        }),
      );
    });
    expect(screen.getByRole("button").textContent).toBe(owner);
  });

  it("keeps the loader when an account-status refresh lands mid-import", () => {
    setHealthy();
    $jobs.set(jobsStatus());
    act(() => {
      $importing.set(true);
    });
    const { container } = render(<SourceHandle />);

    // A focus pull mid-import reads the registry row the import
    // already stamped — the loader must not drop.
    act(() => {
      $accountStatus.set(
        mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
      );
    });

    // eslint-disable-next-line testing-library/no-container, testing-library/no-node-access
    expect(container.querySelector(".source-handle-spinner")).not.toBeNull();
    expect(screen.queryByText(owner)).toBeNull();
  });

  it("shows a spinner in the header while the model starts — the address moves to the popover", () => {
    setHealthy();
    $jobs.set(readyJobs);
    act(() => {
      $mlxStatus.set(startingStatus);
    });
    const { container } = render(<SourceHandle />);

    // eslint-disable-next-line testing-library/no-container, testing-library/no-node-access
    expect(container.querySelector(".source-handle-spinner")).not.toBeNull();
    expect(screen.queryByText(owner)).toBeNull();
    const dialog = openPopover();
    expect(within(dialog).getByText(owner)).toBeDefined();
    expect(within(dialog).getByText("Starting...")).toBeDefined();
  });

  it("shows a thin progress bar while the index job runs", () => {
    useFakeClock();
    setHealthy();
    $jobs.set(
      jobsStatus({
        embedding_backfill: { phase: "running", processed: 4500, total: 10000 },
      }),
    );
    const { container } = render(<SourceHandle />);

    expect(screen.queryByText(/Index \d+%/)).toBeNull();
    expect(screen.queryByText(owner)).toBeNull();
    // eslint-disable-next-line testing-library/no-container, testing-library/no-node-access
    const bar = container.querySelector<HTMLElement>(".source-handle-progress");
    expect(bar).not.toBeNull();
    // eslint-disable-next-line testing-library/no-node-access
    const fill = bar?.querySelector<HTMLElement>(".source-handle-progress-fill");
    expect(fill).not.toBeNull();
    expect(fill?.style.width).toBe("45%");
  });

  it("shows the error dot beside the address in the header, the details alone in the popover", () => {
    setHealthy();
    $mlxStatus.set(failedStatus);
    const { container } = render(<SourceHandle />);

    // eslint-disable-next-line testing-library/no-container, testing-library/no-node-access
    expect(container.querySelector(".source-handle-error-dot")).not.toBeNull();
    expect(screen.getByRole("button").textContent).toBe(owner);
    const dialog = openPopover();
    expect(within(dialog).getByText("Model error")).toBeDefined();
    expect(within(dialog).queryByText(owner)).toBeNull();
  });

  it("surfaces the lifecycle state as the popover's status line", () => {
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

describe("ambient rotating label", () => {
  function ambient(): HTMLElement | null {
    return screen.queryByText(/^(Reading|Indexing|Preparing)…$/) ?? null;
  }

  it("cycles Reading, Indexing, Preparing on a three-second cadence with a soft fade", () => {
    useFakeClock();
    setHealthy();
    setRunningJob(1_000, T0);
    render(<SourceHandle />);

    expect(screen.getByText("Reading…")).toBeDefined();

    // The rotation interval fires: the current word fades out first —
    // the old word is still on screen through the fade window.
    act(() => {
      vi.advanceTimersByTime(3_000);
    });
    const fading = ambient();
    expect(fading).not.toBeNull();
    expect(fading?.classList.contains("source-handle-ambient-fading")).toBe(
      true,
    );
    expect(screen.getByText("Reading…")).toBeDefined();

    // The fade completes and the next word is in, holding its opacity.
    act(() => {
      vi.advanceTimersByTime(200);
    });
    expect(screen.getByText("Indexing…")).toBeDefined();
    expect(ambient()?.classList.contains("source-handle-ambient-fading")).toBe(
      false,
    );

    act(() => {
      vi.advanceTimersByTime(3_200);
    });
    expect(screen.getByText("Preparing…")).toBeDefined();

    // And the cycle wraps back to the first word.
    act(() => {
      vi.advanceTimersByTime(3_200);
    });
    expect(screen.getByText("Reading…")).toBeDefined();
  });

  it("keeps the label absent at rest — the header shows the address alone", () => {
    setHealthy();
    $jobs.set(readyJobs);
    render(<SourceHandle />);

    expect(ambient()).toBeNull();
    expect(screen.getByRole("button").textContent).toBe(owner);
  });

  it("keeps the label absent when only an error is recorded — the red dot wins", () => {
    setHealthy();
    $mlxStatus.set(failedStatus);
    render(<SourceHandle />);

    expect(ambient()).toBeNull();
    expect(screen.getByRole("button").textContent).toBe(owner);
  });

  it("sits to the left of the indicator on the same line", () => {
    setHealthy();
    act(() => {
      $importing.set(true);
    });
    const { container } = render(<SourceHandle />);

    const button = screen.getByRole("button");
    const label = ambient();
    expect(label).not.toBeNull();
    // eslint-disable-next-line testing-library/no-container, testing-library/no-node-access
    const indicator = container.querySelector(".source-handle-spinner");
    expect(indicator).not.toBeNull();
    // eslint-disable-next-line testing-library/no-node-access
    expect(button.firstElementChild).toBe(label);
    // eslint-disable-next-line testing-library/no-node-access
    expect(label?.nextElementSibling).toBe(indicator);
  });

  // The fade lives in CSS, where the media query applies; the assertion
  // stays at stylesheet level — the shipped file must still hold still
  // under reduced motion.
  it("ships the reduced-motion override that disables the fade", () => {
    const css = readFileSync(
      join(process.cwd(), "src", "modules", "main", "SourceHandle.css"),
      "utf8",
    );
    const reduced = /@media \(prefers-reduced-motion: reduce\) \{[\s\S]*?\n\}/.exec(
      css,
    );
    expect(reduced).not.toBeNull();
    expect(reduced?.[0]).toContain(".source-handle-ambient");
    expect(reduced?.[0]).toContain("transition: none");
  });

  it("holds the first word without rotation under reduced motion", () => {
    vi.stubGlobal(
      "matchMedia",
      vi.fn().mockReturnValue({ matches: true }),
    );
    useFakeClock();
    setHealthy();
    setRunningJob(1_000, T0);
    render(<SourceHandle />);

    expect(screen.getByText("Reading…")).toBeDefined();
    // Far past several rotation periods: no advance, no fade out.
    act(() => {
      vi.advanceTimersByTime(10_000);
    });
    expect(screen.getByText("Reading…")).toBeDefined();
    expect(screen.queryByText("Indexing…")).toBeNull();
    expect(screen.queryByText("Preparing…")).toBeNull();
    expect(ambient()?.classList.contains("source-handle-ambient-fading")).toBe(
      false,
    );
  });
});
