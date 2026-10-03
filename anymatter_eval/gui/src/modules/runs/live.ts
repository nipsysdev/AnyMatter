import { atom } from "nanostores";
import { runStart, runStop } from "../engine/client";
import { parseStreamLine, type RunStreamEvent } from "../engine/types";

// One engine invocation at a time (story decision #2): the GUI queues
// scenarios itself, so this store tracks exactly one live run. The
// terminal state survives until the next start so the launch page and
// the close-confirmation can read how the last run ended.
export type LiveRunState =
  | { status: "idle" }
  | { status: "starting"; scenario: string }
  | {
      status: "running";
      scenario: string;
      repeats: number;
      repeat: number;
      phase: string;
      done: number;
      total: number;
      etaMs: number | null;
      recordPath: string | null;
      events: RunStreamEvent[];
    }
  | { status: "stopping"; scenario: string }
  | {
      status: "ended";
      scenario: string;
      exit: number | null;
      stoppedByUser: boolean;
      stderrTail: string;
    };

export const $liveRun = atom<LiveRunState>({ status: "idle" });

// Progress samples are throttled by the engine; keep a bounded tail
// so a long run cannot grow the store without limit.
const MAX_EVENTS = 400;

export async function startRun(scenario: string) {
  const current = $liveRun.get();
  if (current.status === "starting" || current.status === "running" || current.status === "stopping") {
    return;
  }
  $liveRun.set({ status: "starting", scenario });
  try {
    await runStart(scenario, (line) => {
      const event = parseStreamLine(line);
      if (!event) return;
      absorb(event);
    });
  } catch (error) {
    $liveRun.set({
      status: "ended",
      scenario,
      exit: null,
      stoppedByUser: false,
      stderrTail: error instanceof Error ? error.message : String(error),
    });
  }
}

export async function stopRun() {
  const current = $liveRun.get();
  if (current.status !== "running" && current.status !== "starting") return;
  $liveRun.set({ status: "stopping", scenario: current.scenario });
  await runStop();
}

function absorb(event: RunStreamEvent) {
  const current = $liveRun.get();
  if (event.event === "gui_stream_end") {
    $liveRun.set({
      status: "ended",
      scenario:
        current.status === "running" || current.status === "stopping"
          ? current.scenario
          : "",
      exit: event.exit,
      stoppedByUser: event.stopped_by_user,
      stderrTail: event.stderr_tail,
    });
    return;
  }
  if (current.status !== "running" && current.status !== "starting") return;
  const events = [...(current.status === "running" ? current.events : []), event].slice(
    -MAX_EVENTS,
  );
  if (event.event === "run_start") {
    $liveRun.set({
      status: "running",
      scenario: event.scenario,
      repeats: event.repeats,
      repeat: 0,
      phase: "starting",
      done: 0,
      total: 0,
      etaMs: null,
      recordPath: null,
      events,
    });
  } else if (event.event === "progress") {
    $liveRun.set({
      status: "running",
      scenario: current.status === "running" ? current.scenario : "",
      repeats: event.repeats,
      repeat: event.repeat,
      phase: event.phase,
      done: event.done,
      total: event.total,
      etaMs: event.eta_ms,
      recordPath: current.status === "running" ? current.recordPath : null,
      events,
    });
  } else {
    // repeat_done and run_end: keep them in the tail; run_end's record
    // path is surfaced for the ended-view.
    const recordPath =
      event.event === "run_end" ? event.record_path : current.status === "running" ? current.recordPath : null;
    $liveRun.set({
      status: "running",
      scenario: current.status === "running" ? current.scenario : "",
      repeats: current.status === "running" ? current.repeats : 0,
      repeat: current.status === "running" ? current.repeat : 0,
      phase: current.status === "running" ? current.phase : "",
      done: current.status === "running" ? current.done : 0,
      total: current.status === "running" ? current.total : 0,
      etaMs: current.status === "running" ? current.etaMs : null,
      recordPath,
      events,
    });
  }
}

export function resetLiveRun() {
  $liveRun.set({ status: "idle" });
}
