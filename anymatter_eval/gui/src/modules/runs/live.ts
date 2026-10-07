import { atom } from "nanostores";
import { runStart, runStop } from "../engine/client";
import { parseStreamLine, type RunStreamEvent } from "../engine/types";

// Exactly one engine invocation at a time — the GUI queues scenarios
// itself, so this store tracks a single live run. The terminal state
// survives until the next start so the launch page and the
// close-confirmation can read how the last run ended.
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

/// Returns true when the run actually initiated; false when another
/// run occupies the store (the queue treats that as a skip).
export async function startRun(scenario: string): Promise<boolean> {
  const current = $liveRun.get();
  if (current.status === "starting" || current.status === "running" || current.status === "stopping") {
    return false;
  }
  $liveRun.set({ status: "starting", scenario });
  try {
    await runStart(scenario, (line) => {
      const event = parseStreamLine(line);
      if (!event) return;
      absorbEvent(event);
    });
    return true;
  } catch (error) {
    $liveRun.set({
      status: "ended",
      scenario,
      exit: null,
      stoppedByUser: false,
      stderrTail: error instanceof Error ? error.message : String(error),
    });
    return true;
  }
}

export async function stopRun() {
  const current = $liveRun.get();
  if (current.status !== "running" && current.status !== "starting") return;
  // Latch "stopping" only when the backend registered the stop AND the
  // terminal line has not already landed (the kill can beat this
  // invoke's response).
  if (await runStop()) {
    if ($liveRun.get().status !== "ended") {
      $liveRun.set({ status: "stopping", scenario: current.scenario });
    }
  }
}

// Exported for tests; app code drives events through startRun.
export function absorbEvent(event: RunStreamEvent) {
  const current = $liveRun.get();
  if (event.event === "gui_stream_end") {
    absorbTerminal(event, current);
    return;
  }
  if (current.status !== "running" && current.status !== "starting") return;
  const events = [
    ...(current.status === "running" ? current.events : []),
    event,
  ].slice(-MAX_EVENTS);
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
    return;
  }
  const carry = runningFieldsOf(current);
  const progress =
    event.event === "progress" ? progressFieldsOf(event) : undefined;
  $liveRun.set({
    status: "running",
    ...carry,
    ...progress,
    // repeat_done keeps the carried path; run_end surfaces its own.
    recordPath:
      event.event === "run_end" ? event.record_path : carry.recordPath,
    events,
  });
}

interface RunningFields {
  scenario: string;
  repeats: number;
  repeat: number;
  phase: string;
  done: number;
  total: number;
  etaMs: number | null;
  recordPath: string | null;
}

// Fields carried between ephemeral events; a "starting" run has none
// of them yet, so each falls back to its empty value.
function runningFieldsOf(current: LiveRunState): RunningFields {
  return current.status === "running"
    ? {
        scenario: current.scenario,
        repeats: current.repeats,
        repeat: current.repeat,
        phase: current.phase,
        done: current.done,
        total: current.total,
        etaMs: current.etaMs,
        recordPath: current.recordPath,
      }
    : {
        scenario: "",
        repeats: 0,
        repeat: 0,
        phase: "",
        done: 0,
        total: 0,
        etaMs: null,
        recordPath: null,
      };
}

function progressFieldsOf(
  event: Extract<RunStreamEvent, { event: "progress" }>,
): Partial<RunningFields> {
  return {
    repeats: event.repeats,
    repeat: event.repeat,
    phase: event.phase,
    done: event.done,
    total: event.total,
    etaMs: event.eta_ms,
  };
}

// A late or duplicate terminal line must not overwrite the ended
// record (e.g. one already written by a start failure).
function absorbTerminal(
  event: Extract<RunStreamEvent, { event: "gui_stream_end" }>,
  current: LiveRunState,
) {
  if (current.status === "ended") return;
  const knownScenario =
    current.status === "running" || current.status === "stopping";
  $liveRun.set({
    status: "ended",
    scenario: knownScenario ? current.scenario : "",
    exit: event.exit,
    stoppedByUser: event.stopped_by_user,
    stderrTail: event.stderr_tail,
  });
}

export function resetLiveRun() {
  $liveRun.set({ status: "idle" });
}
