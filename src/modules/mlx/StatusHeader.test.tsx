import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { act, cleanup, render } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import { COMMANDS, EVENTS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";
import StatusHeader from "./StatusHeader";
import { failedStatus, readyStatus, startingStatus } from "./fixtures";
import { $mlxStatus, initMlx, type MlxStatus } from "./store";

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
    mockCommands((cmd) => (cmd === COMMANDS.mlxStatus ? startingStatus : null));
    initMlx();
    initMlx(); // second call is a no-op

    const { container } = render(<StatusHeader />);
    await act(async () => {}); // let listen + the one-shot invoke settle

    expect($mlxStatus.get()?.phase).toBe("starting");
    const dot = container.querySelector("header .dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("loading");

    await act(async () => {
      await emit<MlxStatus>(EVENTS.mlxStatus, readyStatus);
    });
    expect($mlxStatus.get()?.phase).toBe("ready");
    expect(dot.getAttribute("data-state")).toBe("ready");
    expect(dot.getAttribute("aria-label")).toBe("Ready");

    await act(async () => {
      await emit<MlxStatus>(EVENTS.mlxStatus, failedStatus);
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
