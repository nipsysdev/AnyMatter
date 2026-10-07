import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, it } from "vitest";
import { parseStreamLine, type RunStreamEvent } from "../engine/types";
import { $liveRun, absorbEvent, resetLiveRun, startRun, stopRun } from "./live";

const runStartLine = JSON.stringify({
  event: "run_start",
  schema_version: 1,
  scenario: "north",
  repeats: 3,
  cli_path: "/cli",
  cli_channel: "debug",
  cli_built: "today",
  model_mode: "sidecar",
  model_acquisition: "door-adopted",
  manifest_path: "/m.db",
  world_hash: "0123",
  manifest_sha256: "a",
});

function terminalLine(exit: number | null, stopped: boolean): string {
  return JSON.stringify({
    event: "gui_stream_end",
    exit,
    stopped_by_user: stopped,
    stderr_tail: "",
  });
}

function parseOrThrow(line: string): RunStreamEvent {
  const event = parseStreamLine(line);
  if (event === undefined) {
    throw new Error(`stream line failed to parse: ${line}`);
  }
  return event;
}

afterEach(() => {
  resetLiveRun();
});

describe("startRun", () => {
  it("initiates from idle and reports the skip when the store is busy", async () => {
    mockIPC((cmd) => {
      if (cmd === "run_start") return null;
      throw new Error(`unexpected command: ${cmd}`);
    });
    expect(await startRun("north")).toBe(true);
    expect($liveRun.get().status).toBe("starting");

    expect(await startRun("other")).toBe(false);
    expect($liveRun.get().status).toBe("starting");
  });

  it("records a transport failure as an ended run", async () => {
    mockIPC(() => {
      throw new Error("backend gone");
    });
    await startRun("north");
    const state = $liveRun.get();
    expect(state.status).toBe("ended");
    if (state.status === "ended") {
      expect(state.stderrTail).toContain("backend gone");
    }
  });
});

describe("stopRun", () => {
  it("latches stopping only when the backend registers the stop", async () => {
    $liveRun.set({ status: "running", scenario: "north", repeats: 3, repeat: 0, phase: "ask", done: 0, total: 10, etaMs: null, recordPath: null, events: [] });

    mockIPC((cmd) => {
      if (cmd === "run_stop") return false;
      throw new Error(`unexpected command: ${cmd}`);
    });
    await stopRun();
    // An unregistered stop changes nothing.
    expect($liveRun.get().status).toBe("running");

    mockIPC((cmd) => {
      if (cmd === "run_stop") return true;
      throw new Error(`unexpected command: ${cmd}`);
    });
    await stopRun();
    expect($liveRun.get().status).toBe("stopping");
  });
});

describe("absorbEvent", () => {
  it("moves through running states with the payload fields", () => {
    $liveRun.set({ status: "starting", scenario: "north" });
    absorbEvent(parseOrThrow(runStartLine));
    let state = $liveRun.get();
    expect(state).toMatchObject({ status: "running", scenario: "north", repeats: 3 });

    absorbEvent(
      parseOrThrow(
        JSON.stringify({
          event: "progress",
          schema_version: 1,
          repeat: 1,
          repeats: 3,
          phase: "extracting",
          done: 4,
          total: 149,
          rate_per_sec: 2,
          eta_ms: 60000,
          elapsed_ms: 1000,
        }),
      ),
    );
    state = $liveRun.get();
    expect(state).toMatchObject({ status: "running", repeat: 1, phase: "extracting", total: 149 });
  });

  it("ends once; a late duplicate terminal line is a no-op", () => {
    $liveRun.set({ status: "running", scenario: "north", repeats: 3, repeat: 2, phase: "ask", done: 9, total: 10, etaMs: null, recordPath: "/r.json", events: [] });
    absorbEvent(parseOrThrow(terminalLine(0, false)));
    expect($liveRun.get()).toMatchObject({ status: "ended", exit: 0, stoppedByUser: false });

    absorbEvent(parseOrThrow(terminalLine(9, true)));
    // The duplicate must not overwrite the first terminal record.
    expect($liveRun.get()).toMatchObject({ status: "ended", exit: 0, stoppedByUser: false });
  });
});
