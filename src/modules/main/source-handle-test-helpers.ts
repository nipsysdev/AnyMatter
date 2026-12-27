import { vi } from "vitest";
import { act, fireEvent, screen } from "@testing-library/react";
import { $accountStatus, $accountDialog, $importing } from "../account/store";
import { mboxAccount, mboxSource } from "../account/fixtures";
import { readyStatus } from "../mlx/fixtures";
import { $mlxStatus } from "../mlx/store";
import { storeStatus } from "../store/fixtures";
import { $storeStatus } from "../store/store";
import { jobsStatus } from "../jobs/fixtures";
import { $jobs } from "../jobs/store";

export const T0 = 1_700_000_000_000;
export const owner = "sarah.chen@northlightstudio.example";
export const readyJobs = jobsStatus();

export function resetSourceHandleAtoms(): void {
  $accountStatus.set(null);
  $accountDialog.set(null);
  $importing.set(false);
  $mlxStatus.set(null);
  $storeStatus.set(null);
  $jobs.set(null);
}

export function useFakeClock(): void {
  vi.useFakeTimers({
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
  });
  vi.setSystemTime(T0);
}

export function setRunningJob(processed: number, atMs: number): void {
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

export function setHealthy(): void {
  $accountStatus.set(
    mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
  );
  $mlxStatus.set(readyStatus);
  $storeStatus.set(storeStatus());
}

export function openPopover(): HTMLElement {
  fireEvent.click(screen.getByRole("button"));
  return screen.getByRole("dialog");
}
