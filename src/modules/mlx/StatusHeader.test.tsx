import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { act, cleanup, render } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import StatusHeader from "./StatusHeader";
import { $mlxStatus, initMlx, type MlxStatus } from "./store";

const readyStatus: MlxStatus = {
  ready: true,
  base_url: "http://127.0.0.1:8787",
  phase: "ready",
  detail: "",
};

const startingStatus: MlxStatus = {
  ready: false,
  base_url: null,
  phase: "starting",
  detail: "Loading model…",
};

const failedStatus: MlxStatus = {
  ready: false,
  base_url: null,
  phase: "failed",
  detail: "boom",
};

// mockIPC wrapper that records every non-event command that reaches the mock.
// shouldMockEvents is always on so `listen`/`emit`/unlisten work.
function mockCommands(
  handler: (cmd: string, payload?: unknown) => unknown,
): string[] {
  const calls: string[] = [];
  mockIPC(
    (cmd, payload) => {
      calls.push(cmd);
      return handler(cmd, payload);
    },
    { shouldMockEvents: true },
  );
  return calls;
}

beforeEach(() => {
  $mlxStatus.set(null);
});

afterEach(() => {
  cleanup();
  clearMocks();
});

describe("StatusHeader event flow", () => {
  it("initMlx binds mlx://status to the atom (idempotent; one-shot loses to events)", async () => {
    // Must be the first test in this file: initMlx's module-level guard
    // binds the listener to whichever mock event system is live right now.
    mockCommands((cmd) => (cmd === "mlx_status" ? startingStatus : null));
    initMlx();
    initMlx(); // second call is a no-op

    const { container } = render(<StatusHeader />);
    await act(async () => {}); // let listen + the one-shot invoke settle

    expect($mlxStatus.get()?.phase).toBe("starting");
    const dot = container.querySelector("header .dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("loading");

    await act(async () => {
      await emit("mlx://status", {
        ready: true,
        base_url: null,
        phase: "ready",
        detail: "",
      });
    });
    expect($mlxStatus.get()?.phase).toBe("ready");
    expect(dot.getAttribute("data-state")).toBe("ready");
    expect(dot.getAttribute("aria-label")).toBe("Ready");

    await act(async () => {
      await emit("mlx://status", {
        ready: false,
        base_url: null,
        phase: "failed",
        detail: "boom",
      });
    });
    expect($mlxStatus.get()?.phase).toBe("failed");
    expect(dot.getAttribute("data-state")).toBe("failed");
    expect(dot.getAttribute("aria-label")).toBe("Error");
  });
});

describe("StatusHeader render", () => {
  it("shows the ready dot when the atom reports ready", () => {
    $mlxStatus.set(readyStatus);
    const { container } = render(<StatusHeader />);

    const dot = container.querySelector("header .dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("ready");
    expect(dot.getAttribute("aria-label")).toBe("Ready");
    expect(dot.getAttribute("role")).toBe("status");
  });

  it("shows the loading dot while the atom reports starting (or is still null)", () => {
    const { container } = render(<StatusHeader />);

    const dot = container.querySelector("header .dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("loading");
    expect(dot.getAttribute("aria-label")).toBe("Starting");

    $mlxStatus.set(startingStatus);
    expect(dot.getAttribute("data-state")).toBe("loading");
    expect(dot.getAttribute("aria-label")).toBe("Starting");
  });

  it("shows the failed dot when the atom reports failed", () => {
    $mlxStatus.set(failedStatus);
    const { container } = render(<StatusHeader />);

    const dot = container.querySelector("header .dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("failed");
    expect(dot.getAttribute("aria-label")).toBe("Error");
  });
});
