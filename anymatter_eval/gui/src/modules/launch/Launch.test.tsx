import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { $page } from "../nav/store";
import { $liveRun, resetLiveRun } from "../runs/live";
import {
  launchRunsFixture,
  launchScenariosFixture,
} from "./fixtures";
import { $launchQueue } from "./queue";
import { $launchData } from "./store";
import Launch from "./Launch";

// mockIPC stands in for every engine call; run_start only records the
// scenario — the tests drive $liveRun directly, so the queue advances
// on hand-set "ended" states with no real timers. Each branch returns
// the shape its real invoke would, so the handler's return type is
// unknown by construction.
function mockEngine() {
  const started: string[] = [];
  let stopCalls = 0;
  mockIPC((cmd, args): unknown => {
    if (cmd === "engine_cmd") {
      const subcommand = (args as { args: string[] }).args[0];
      const docs: Record<string, unknown> = {
        scenarios: launchScenariosFixture,
        runs: launchRunsFixture,
      };
      if (subcommand === undefined || !(subcommand in docs)) {
        throw new Error(`unexpected engine command: ${String(subcommand)}`);
      }
      return { exit: 0, stdout: JSON.stringify(docs[subcommand]), stderr: "" };
    }
    if (cmd === "run_start") {
      started.push((args as { scenario: string }).scenario);
      return null;
    }
    if (cmd === "run_stop") {
      stopCalls += 1;
      return true;
    }
    return null;
  });
  return {
    started,
    stopCalls: () => stopCalls,
  };
}

function setRunning(scenario: string, recordPath: string | null = null) {
  act(() => {
    $liveRun.set({
      status: "running",
      scenario,
      repeats: 3,
      repeat: 1,
      phase: "generate",
      done: 40,
      total: 151,
      etaMs: 125_000,
      recordPath,
      events: [],
    });
  });
}

function setEnded(scenario: string, stoppedByUser = false) {
  act(() => {
    $liveRun.set({
      status: "ended",
      scenario,
      exit: stoppedByUser ? 1 : 0,
      stoppedByUser,
      stderrTail: "",
    });
  });
}

beforeEach(() => {
  $launchData.set({ status: "loading" });
  $launchQueue.set({ remaining: [], done: [] });
  resetLiveRun();
});

afterEach(() => {
  // A failed assertion can leave the queue drain suspended waiting
  // for a terminal state; end it so the next test starts idle.
  $liveRun.set({
    status: "ended",
    scenario: "",
    exit: null,
    stoppedByUser: false,
    stderrTail: "",
  });
  resetLiveRun();
  vi.restoreAllMocks();
});

describe("Launch", () => {
  it("lists scenarios with corpus size, time cost, and a summed selection total", async () => {
    mockEngine();
    const user = userEvent.setup();

    render(<Launch />);

    expect(await screen.findByText("Northlight Machine")).toBeInTheDocument();
    expect(screen.getByText("quiet-desk")).toBeInTheDocument();
    expect(screen.getByText("151 emails · ~25 min")).toBeInTheDocument();
    expect(screen.getByText("42 emails · ~15 min")).toBeInTheDocument();
    // Pre-selected: the newest run's scenario.
    expect(screen.getByText("1 scenario · ~25 min")).toBeInTheDocument();

    await user.click(screen.getByRole("checkbox", { name: /quiet-desk/ }));
    expect(screen.getByText("2 scenarios · ~40 min")).toBeInTheDocument();
  });

  it("runs the selected queue in order, shows the recorded line, and reports the total", async () => {
    const engine = mockEngine();
    const user = userEvent.setup();

    render(<Launch />);
    await screen.findByText("Northlight Machine");
    await user.click(screen.getByRole("checkbox", { name: /quiet-desk/ }));
    await user.click(screen.getByRole("button", { name: "Start" }));

    await waitFor(() => {
      expect(engine.started).toEqual(["northlight-machine"]);
    });

    setRunning("northlight-machine", "/runs/north-3.record");
    setEnded("northlight-machine");
    expect(
      await screen.findByText("Recorded: north-3.record"),
    ).toBeInTheDocument();

    await waitFor(() => {
      expect(engine.started).toEqual(["northlight-machine", "quiet-desk"]);
    });

    setEnded("quiet-desk");

    expect(await screen.findByText("Done — 2 runs recorded")).toBeInTheDocument();
    expect(screen.getByText("northlight-machine — recorded")).toBeInTheDocument();
    expect(screen.getByText("quiet-desk — recorded")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Back to dashboard" }));
    expect($page.get()).toEqual({ kind: "dashboard" });
  });

  it("shows only the last eight stream events while running", async () => {
    const engine = mockEngine();
    const user = userEvent.setup();

    render(<Launch />);
    await screen.findByText("Northlight Machine");
    await user.click(screen.getByRole("button", { name: "Start" }));

    await waitFor(() => {
      expect(engine.started).toEqual(["northlight-machine"]);
    });

    act(() => {
      $liveRun.set({
        status: "running",
        scenario: "northlight-machine",
        repeats: 3,
        repeat: 1,
        phase: "generate",
        done: 150,
        total: 151,
        etaMs: 42_000,
        recordPath: null,
        events: Array.from({ length: 10 }, (_, index) => ({
          event: "progress" as const,
          schema_version: 1,
          repeat: 1,
          repeats: 3,
          phase: "generate",
          done: 100 + index,
          total: 151,
          rate_per_sec: 4.5,
          eta_ms: 42_000,
          elapsed_ms: (100 + index) * 222,
        })),
      });
    });

    expect(screen.getByText(/generate · 150\/151 · ETA 0:42/)).toBeInTheDocument();
    expect(screen.getByText("5/s")).toBeInTheDocument();
    expect(
      screen.queryByText(/generate 100\/151/),
    ).not.toBeInTheDocument();
    expect(screen.getByText(/generate 109\/151/)).toBeInTheDocument();
    // The whole-run bar rides on top of the phase bar.
    expect(screen.getByText(/whole run · ~/)).toBeInTheDocument();

    // Let the queue drain finish so the next test starts idle.
    setEnded("northlight-machine");
    await screen.findByText("Done — 1 run recorded");
  });

  it("hides all repeat language on a single-pass run", async () => {
    const engine = mockEngine();
    const user = userEvent.setup();

    render(<Launch />);
    await screen.findByText("Northlight Machine");
    await user.click(screen.getByRole("button", { name: "Start" }));

    await waitFor(() => {
      expect(engine.started).toEqual(["northlight-machine"]);
    });

    act(() => {
      $liveRun.set({
        status: "running",
        scenario: "northlight-machine",
        repeats: 1,
        repeat: 0,
        phase: "generate",
        done: 120,
        total: 151,
        etaMs: 42_000,
        recordPath: null,
        events: [
          {
            event: "progress" as const,
            schema_version: 1,
            repeat: 0,
            repeats: 1,
            phase: "generate",
            done: 120,
            total: 151,
            rate_per_sec: 4.5,
            eta_ms: 42_000,
            elapsed_ms: 1000,
          },
        ],
      });
    });

    expect(screen.getByText(/^generate$/)).toBeInTheDocument();
    expect(screen.queryByText(/repeat/)).not.toBeInTheDocument();

    setEnded("northlight-machine");
    await screen.findByText("Done — 1 run recorded");
  });

  it("stops mid-queue: kills the run and clears the remaining queue", async () => {
    const engine = mockEngine();
    const user = userEvent.setup();

    render(<Launch />);
    await screen.findByText("Northlight Machine");
    await user.click(screen.getByRole("checkbox", { name: /quiet-desk/ }));
    await user.click(screen.getByRole("button", { name: "Start" }));

    await waitFor(() => {
      expect(engine.started).toEqual(["northlight-machine"]);
    });

    await user.click(screen.getByRole("button", { name: "Stop" }));
    expect(
      await screen.findByText("A run is in progress — stop it?"),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Stop run" }));

    expect(engine.stopCalls()).toBe(1);
    setEnded("northlight-machine", true);

    await screen.findByText("Stopped — 0 runs recorded");
    await waitFor(() => {
      expect(engine.started).toEqual(["northlight-machine"]);
    });
    expect(screen.getByText("northlight-machine — stopped, recorded nothing")).toBeInTheDocument();
  });
});
