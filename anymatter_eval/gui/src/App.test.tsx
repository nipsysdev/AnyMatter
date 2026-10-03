import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { emit } from "@tauri-apps/api/event";
import { afterEach, describe, expect, it } from "vitest";
import App from "./App";
import { $liveRun } from "./modules/runs/live";
import { mockCommands } from "./testing/mock-commands";

afterEach(() => {
  cleanup();
  $liveRun.set({ status: "idle" });
});

describe("close while a run is live", () => {
  it("asks, stops through the backend, and closes once the backend is idle", async () => {
    $liveRun.set({
      status: "running",
      scenario: "north",
      repeats: 3,
      repeat: 0,
      phase: "ask",
      done: 1,
      total: 10,
      etaMs: null,
      recordPath: null,
      events: [],
    });
    const invoked = mockCommands((cmd) => {
      if (cmd === "run_stop") return true;
      if (cmd === "run_status") return false;
      return null;
    });

    render(<App />);
    await act(async () => {
      await emit("close-requested-while-running");
    });
    expect(
      await screen.findByText("A run is in progress — stop it?"),
    ).toBeInTheDocument();

    fireEvent.click(screen.getByText("Stop and close"));
    await waitFor(() => {
      expect(invoked).toContain("run_stop");
    });

    // The engine's terminal line ends the store-side run; only then
    // may the pending close poll the backend and go through.
    await act(async () => {
      $liveRun.set({
        status: "ended",
        scenario: "north",
        exit: null,
        stoppedByUser: true,
        stderrTail: "",
      });
    });

    await waitFor(() => {
      expect(invoked).toContain("run_status");
      expect(invoked).toContain("plugin:window|close");
    });
  });

  it("cancelling keeps the window open and the run untouched", async () => {
    const invoked = mockCommands(() => null);
    $liveRun.set({
      status: "running",
      scenario: "north",
      repeats: 3,
      repeat: 0,
      phase: "ask",
      done: 1,
      total: 10,
      etaMs: null,
      recordPath: null,
      events: [],
    });

    render(<App />);
    await act(async () => {
      await emit("close-requested-while-running");
    });
    fireEvent.click(await screen.findByText("Keep running"));

    await waitFor(() => {
      expect(
        screen.queryByText("A run is in progress — stop it?"),
      ).not.toBeInTheDocument();
    });
    expect(invoked).not.toContain("run_stop");
  });

  it("a busy backend answer blocks the pending close", async () => {
    $liveRun.set({
      status: "running",
      scenario: "north",
      repeats: 3,
      repeat: 0,
      phase: "ask",
      done: 1,
      total: 10,
      etaMs: null,
      recordPath: null,
      events: [],
    });
    const invoked = mockCommands((cmd) => {
      if (cmd === "run_stop") return true;
      if (cmd === "run_status") return true;
      return null;
    });

    render(<App />);
    await act(async () => {
      await emit("close-requested-while-running");
    });
    fireEvent.click(await screen.findByText("Stop and close"));

    await act(async () => {
      $liveRun.set({
        status: "ended",
        scenario: "north",
        exit: null,
        stoppedByUser: true,
        stderrTail: "",
      });
    });

    // The backend still reports a live run: the window must stay open.
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(invoked).toContain("run_status");
    expect(invoked).not.toContain("plugin:window|close");
  });
});
