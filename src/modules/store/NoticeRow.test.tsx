import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, render, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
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
  cleanup();
  clearMocks();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("NoticeRow", () => {
  it("renders nothing before the store status pull resolves", () => {
    const { container } = render(<NoticeRow />);

    expect(container.querySelector(".notice")).toBeNull();
  });

  it("renders nothing when no derivation wipe has ever run", () => {
    $storeStatus.set(storeStatus());
    const { container } = render(<NoticeRow />);

    expect(container.querySelector(".notice")).toBeNull();
  });

  it("shows the static notice line for a recent full wipe", () => {
    $storeStatus.set(
      storeStatus({
        lastDerivationWipeUnixMs: Date.now(),
        lastDerivationWipeScope: "full",
      }),
    );
    render(<NoticeRow />);

    expect(screen.getByText(NOTICE_TEXT)).toBeDefined();
    expect(screen.getByText("AnyMatter update: re-processing your mail"))
      .toBeDefined();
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
        lastDerivationWipeScope: "full",
      }),
    );
    const { container } = render(<NoticeRow />);

    expect(container.querySelector(".notice")).toBeNull();
  });

  it("auto-hides once the notice window elapses while the popover stays open", () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    $storeStatus.set(
      storeStatus({
        lastDerivationWipeUnixMs: Date.now(),
        lastDerivationWipeScope: "full",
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
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    const calls = mockCommands(() => Promise.reject(new Error("store closed")));
    const { container } = render(<NoticeRow />);

    await act(async () => {
      initStore();
      await new Promise((resolve) => setTimeout(resolve, 0));
    });

    expect(calls).toContain(COMMANDS.storeStatus);
    expect(errorSpy).toHaveBeenCalled();
    expect($storeStatus.get()).toBeNull();
    expect(container.querySelector(".notice")).toBeNull();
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
