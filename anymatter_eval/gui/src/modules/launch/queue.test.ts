import { afterEach, describe, expect, it, vi } from "vitest";
import { $liveRun, resetLiveRun } from "../runs/live";
import { $launchQueue, queueBusy, startQueue, stopQueue } from "./queue";

// The queue's terminal waits and skip paths are pure store logic —
// drive them with owned-ended outcomes, no engine.
afterEach(() => {
  resetLiveRun();
  $launchQueue.set({ remaining: [], done: [] });
  vi.restoreAllMocks();
});

function endRun(exit: number | null, stopped: boolean) {
  $liveRun.set({
    ...$liveRun.get(),
    ownedEnded: { exit, stoppedByUser: stopped, stderrTail: "", runId: null },
  });
}

describe("queue", () => {
  it("runs scenarios one at a time and records each outcome", async () => {
    const startRun = await import("../runs/live").then((m) =>
      vi.spyOn(m, "startRun").mockResolvedValue(true),
    );
    startQueue(["a", "b"]);
    endRun(0, false);
    endRun(0, false);

    await vi.waitFor(() => {
      expect($launchQueue.get().done.map((entry) => entry.scenario)).toEqual([
        "a",
        "b",
      ]);
      expect(queueBusy()).toBe(false);
    });
    expect(startRun).toHaveBeenCalledTimes(2);
  });

  it("halts without starting the next scenario after a user stop", async () => {
    await import("../runs/live").then((m) =>
      vi.spyOn(m, "startRun").mockResolvedValue(true),
    );
    startQueue(["a", "b", "c"]);
    endRun(1, true);

    await vi.waitFor(() => {
      expect($launchQueue.get().done).toHaveLength(1);
    });
    expect($launchQueue.get().remaining).toEqual([]);
    expect(queueBusy()).toBe(false);
  });

  it("skips and halts when a start does not initiate", async () => {
    await import("../runs/live").then((m) =>
      vi.spyOn(m, "startRun").mockResolvedValue(false),
    );
    startQueue(["a", "b"]);
    await vi.waitFor(() => {
      expect($launchQueue.get().done).toEqual([
        { scenario: "a", exit: null, stoppedByUser: false, skipped: true },
      ]);
    });
    expect($launchQueue.get().remaining).toEqual([]);
    expect(queueBusy()).toBe(false);
  });

  it("stopQueue clears the remaining queue and forwards the stop", async () => {
    const stopSpy = await import("../runs/live").then((m) =>
      vi.spyOn(m, "stopRun").mockResolvedValue(undefined),
    );
    await import("../runs/live").then((m) =>
      vi.spyOn(m, "startRun").mockResolvedValue(true),
    );
    startQueue(["a", "b"]);
    stopQueue();
    expect($launchQueue.get().remaining).toEqual([]);
    expect(stopSpy).toHaveBeenCalled();
    endRun(0, true);
    await vi.waitFor(() => {
      expect(queueBusy()).toBe(false);
    });
  });
});
