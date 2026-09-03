import { afterEach, describe, expect, it, vi } from "vitest";
import { clearMocks } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import { COMMANDS, EVENTS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";
import { failedStatus, readyStatus, startingStatus } from "./fixtures";
import type { MlxStatus } from "./store";

// initStatusStream latches its per-event init guard for the app
// lifetime; reset the module registry so each test gets a fresh guard
// and its own mocked-IPC event bus.
async function freshMlx() {
  vi.resetModules();
  return await import("./store");
}

function settle(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

afterEach(() => {
  clearMocks();
});

describe("initMlx", () => {
  it("seeds from the one-shot, then follows mlx://status events (double init is idempotent)", async () => {
    mockCommands((cmd) => (cmd === COMMANDS.mlxStatus ? startingStatus : null));
    const { $mlxStatus, initMlx } = await freshMlx();

    initMlx();
    initMlx();
    await settle();

    expect($mlxStatus.get()).toBe(startingStatus);

    await emit<MlxStatus>(EVENTS.mlxStatus, readyStatus);
    expect($mlxStatus.get()).toBe(readyStatus);

    await emit<MlxStatus>(EVENTS.mlxStatus, failedStatus);
    expect($mlxStatus.get()).toBe(failedStatus);
  });

  it("ignores the startup one-shot when an event already delivered fresher state", async () => {
    let resolveStartup!: (s: MlxStatus) => void;
    const startupPull = new Promise<MlxStatus>((resolve) => {
      resolveStartup = resolve;
    });
    mockCommands((cmd) => (cmd === COMMANDS.mlxStatus ? startupPull : null));
    const { $mlxStatus, initMlx } = await freshMlx();

    initMlx();
    await emit<MlxStatus>(EVENTS.mlxStatus, readyStatus);
    expect($mlxStatus.get()).toBe(readyStatus);

    resolveStartup(startingStatus);
    await settle();
    expect($mlxStatus.get()).toBe(readyStatus);
  });
});
