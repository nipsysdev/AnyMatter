import { afterEach, beforeEach, vi } from "vitest";
import { act, fireEvent, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import { $accountStatus, $accountStatusFailed } from "./store";
import { appleAccount, mboxAccount, noSourceAccount } from "./fixtures";
import { $jobs } from "../jobs/store";
import { $ingestStatus } from "../ingest/store";
import { $mlxStatus } from "../mlx/store";
import type { AccountStatus, SourceKind } from "./ipc";

export const appleStatus = appleAccount();
export const freshStatus = noSourceAccount();

export function accountStatusFixture(
  source: SourceKind | null,
): AccountStatus {
  if (source === null) return freshStatus;
  return source === "apple" ? appleStatus : mboxAccount("Archive");
}

export type InvokeLog = { cmd: string; payload?: unknown };

export function loggingHandler(
  log: InvokeLog[],
  answers: Partial<Record<string, (payload?: unknown) => unknown>>,
) {
  return (cmd: string, payload?: unknown) => {
    log.push({ cmd, payload });
    const answer = answers[cmd];
    return answer === undefined ? null : answer(payload);
  };
}

// The dialog reads the file label through the Tauri path API; answer
// it the way the real command would.
export function withBasename(
  answers: Partial<Record<string, (payload?: unknown) => unknown>>,
): Partial<Record<string, (payload?: unknown) => unknown>> {
  return {
    ...answers,
    "plugin:path|basename": (payload?: unknown) => {
      const path = (payload as { path: string }).path;
      return path.slice(path.lastIndexOf("/") + 1);
    },
  };
}

// Fake timers power the poll and the connected-screen countdown, so all
// async settling goes through timer advancement — waitFor's real
// timers would hang under them.
export async function flush(ms = 0) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

export async function chooseSource(name: RegExp | string) {
  fireEvent.click(screen.getByRole("radio", { name }));
  fireEvent.click(screen.getByRole("button", { name: "Continue" }));
  await flush();
}

export const DROP_ZONE_LABEL =
  "Drop your .mbox file or exported mailbox here";
export const DRAG_INSIDE = { x: 60, y: 40 };
export const DRAG_OUTSIDE = { x: 420, y: 320 };

// happy-dom lays nothing out, so the hit-test's bounding rect is pinned
// to a fixed box and drag points are emitted against it.
export function stubDropZoneRect() {
  const zone = screen.getByRole("button", { name: DROP_ZONE_LABEL });
  zone.getBoundingClientRect = () => ({
    x: 0,
    y: 0,
    width: 320,
    height: 200,
    left: 0,
    top: 0,
    right: 320,
    bottom: 200,
    toJSON: () => ({}),
  });
}

export function dropFile(paths: string[], position: { x: number; y: number }) {
  void emit("tauri://drag-drop", { paths, position });
}

export function setupDialogTest() {
  beforeEach(() => {
    // Reset before the test installs its own mock, never after it: RTL's
    // global cleanup unmounts at the end of the NEXT hook cycle, and an
    // unmount whose unlisten lands on a cleared mock rejects unhandled
    // (the rejection is created inside the API's combined unlisten, out
    // of reach of any local catch).
    clearMocks();
    vi.useFakeTimers();
    $accountStatus.set(null);
    $accountStatusFailed.set(false);
    $jobs.set(null);
    $ingestStatus.set(null);
    $mlxStatus.set(null);
  });
  afterEach(() => {
    vi.runOnlyPendingTimers();
    vi.useRealTimers();
  });
}
