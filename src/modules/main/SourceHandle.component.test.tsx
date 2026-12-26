import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, render, screen, within } from "@testing-library/react";
import SourceHandle from "./SourceHandle";
import { mboxAccount, mboxSource } from "../account/fixtures";
import { $accountDialog, $accountStatus, $importing } from "../account/store";
import { failedStatus, readyStatus, startingStatus } from "../mlx/fixtures";
import { $mlxStatus } from "../mlx/store";
import { storeStatus } from "../store/fixtures";
import { $storeStatus } from "../store/store";
import { jobsStatus } from "../jobs/fixtures";
import { $jobs } from "../jobs/store";
import { STALL_AFTER_MS } from "../jobs/eta";
import {
  openPopover,
  owner,
  readyJobs,
  resetSourceHandleAtoms,
  setHealthy,
  setRunningJob,
  T0,
  useFakeClock,
} from "./source-handle-test-helpers";

beforeEach(() => {
  resetSourceHandleAtoms();
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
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
