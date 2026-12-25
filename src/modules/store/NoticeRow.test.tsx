import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, render, screen } from "@testing-library/react";
import { clearMocks, mockWindows } from "@tauri-apps/api/mocks";
import NoticeRow, {
  NOTICE_TEXT,
  NOTICE_WINDOW_MS,
  noticeVisible,
} from "./NoticeRow";
import { storeStatus } from "./fixtures";
import { $storeStatus, initStore } from "./store";
import { COMMANDS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";

beforeEach(() => {
  $storeStatus.set(null);
});

afterEach(() => {
  clearMocks();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("NoticeRow", () => {
  it("renders nothing before the store status pull resolves", () => {
    render(<NoticeRow />);

    expect(screen.queryByText(NOTICE_TEXT)).toBeNull();
  });

  it("renders nothing when no derivation wipe has ever run", () => {
    $storeStatus.set(storeStatus());
    render(<NoticeRow />);

    expect(screen.queryByText(NOTICE_TEXT)).toBeNull();
  });

  it("shows the static notice line for a recent bodies wipe", () => {
    $storeStatus.set(
      storeStatus({
        lastDerivationWipeUnixMs: Date.now(),
        lastDerivationWipeScope: "bodies",
      }),
    );
    render(<NoticeRow />);

    expect(screen.getByText("AnyMatter update: re-processing your mail"))
      .toBeDefined();
  });

  it("shows the same static notice line for a recent kb wipe", () => {
    $storeStatus.set(
      storeStatus({
        lastDerivationWipeUnixMs: Date.now(),
        lastDerivationWipeScope: "kb",
      }),
    );
    render(<NoticeRow />);

    expect(screen.getByText(NOTICE_TEXT)).toBeDefined();
  });

  it("shows the same static notice line for a recent bodies wipe", () => {
    $storeStatus.set(
      storeStatus({
        lastDerivationWipeUnixMs: Date.now(),
        lastDerivationWipeScope: "bodies",
      }),
    );
    render(<NoticeRow />);

    expect(screen.getByText(NOTICE_TEXT)).toBeDefined();
  });

  it("never renders a wipe older than the notice window", () => {
    $storeStatus.set(
      storeStatus({
        lastDerivationWipeUnixMs: Date.now() - (NOTICE_WINDOW_MS + 1),
        lastDerivationWipeScope: "bodies",
      }),
    );
    render(<NoticeRow />);

    expect(screen.queryByText(NOTICE_TEXT)).toBeNull();
  });

  it("auto-hides once the notice window elapses while the window stays open", () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    $storeStatus.set(
      storeStatus({
        lastDerivationWipeUnixMs: Date.now(),
        lastDerivationWipeScope: "bodies",
      }),
    );
    render(<NoticeRow />);

    expect(screen.getByText(NOTICE_TEXT)).toBeDefined();

    act(() => {
      vi.advanceTimersByTime(NOTICE_WINDOW_MS + 1);
    });
    expect(screen.queryByText(NOTICE_TEXT)).toBeNull();
  });

  it("stays hidden without crashing when the store_status pull rejects", async () => {
    mockWindows("main");
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    const calls = mockCommands(() => Promise.reject(new Error("store closed")));
    render(<NoticeRow />);

    await act(async () => {
      initStore();
      await new Promise((resolve) => setTimeout(resolve, 0));
    });

    expect(calls).toContain(COMMANDS.storeStatus);
    expect(errorSpy).toHaveBeenCalled();
    expect($storeStatus.get()).toBeNull();
    expect(screen.queryByText(NOTICE_TEXT)).toBeNull();
  });
});

describe("noticeVisible", () => {
  it("is visible exactly at the window boundary and hidden one ms later", () => {
    const wipeUnixMs = 1_000_000;

    expect(noticeVisible(wipeUnixMs, wipeUnixMs + NOTICE_WINDOW_MS)).toBe(true);
    expect(noticeVisible(wipeUnixMs, wipeUnixMs + NOTICE_WINDOW_MS + 1)).toBe(
      false,
    );
  });

  it("ignores null and absent wipe timestamps", () => {
    expect(noticeVisible(null, 5_000_000)).toBe(false);
    expect(noticeVisible(undefined, 5_000_000)).toBe(false);
  });
});
