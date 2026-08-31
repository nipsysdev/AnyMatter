import { afterEach, describe, expect, it, vi } from "vitest";
import { clearMocks, mockWindows } from "@tauri-apps/api/mocks";
import { TauriEvent, emit } from "@tauri-apps/api/event";
import { storeStatus } from "./fixtures";
import type { StoreStatus } from "./store";
import { COMMANDS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";

afterEach(() => {
  clearMocks();
});

// initStore latches its init guard for the app lifetime; reset the module
// registry so each test gets a fresh guard and its own mocked-IPC event bus.
async function freshStore() {
  vi.resetModules();
  return await import("./store");
}

function settle(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

describe("initStore", () => {
  it("invokes store_status again on focus and updates the atom", async () => {
    const startup = storeStatus({ messages: 1 });
    const refocused = storeStatus({
      messages: 2,
      lastDerivationWipeUnixMs: Date.now(),
      lastDerivationWipeScope: "full",
    });
    let pulls = 0;
    mockWindows("popover");
    const calls = mockCommands(() => {
      pulls += 1;
      return pulls === 1 ? startup : refocused;
    });
    const { $storeStatus, initStore } = await freshStore();

    initStore();
    await settle();

    expect(calls).toEqual([COMMANDS.storeStatus]);
    expect($storeStatus.get()).toBe(startup);

    await emit(TauriEvent.WINDOW_FOCUS);
    await settle();

    expect(calls).toEqual([COMMANDS.storeStatus, COMMANDS.storeStatus]);
    expect($storeStatus.get()).toBe(refocused);
  });

  it("does not re-pull when the popover loses focus", async () => {
    mockWindows("popover");
    const calls = mockCommands(() => storeStatus());
    const { initStore } = await freshStore();

    initStore();
    await settle();
    await emit(TauriEvent.WINDOW_BLUR);
    await settle();

    expect(calls).toEqual([COMMANDS.storeStatus]);
  });

  it("skips the focus re-pull while the startup pull is still in flight", async () => {
    let finishStartup!: (s: StoreStatus) => void;
    const startupPull = new Promise<StoreStatus>((resolve) => {
      finishStartup = resolve;
    });
    let pulls = 0;
    mockWindows("popover");
    const calls = mockCommands(() => {
      pulls += 1;
      return pulls === 1 ? startupPull : storeStatus({ messages: 2 });
    });
    const { $storeStatus, initStore } = await freshStore();

    initStore();
    await emit(TauriEvent.WINDOW_FOCUS);

    expect(calls).toEqual([COMMANDS.storeStatus]);
    expect($storeStatus.get()).toBeNull();

    finishStartup(storeStatus({ messages: 1 }));
    await settle();
    expect($storeStatus.get()?.messages).toBe(1);

    await emit(TauriEvent.WINDOW_FOCUS);
    await settle();

    expect(calls).toEqual([COMMANDS.storeStatus, COMMANDS.storeStatus]);
    expect($storeStatus.get()?.messages).toBe(2);
  });
});
