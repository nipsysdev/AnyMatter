import { atom } from "nanostores";
import { $liveRun, startRun, stopRun, type LiveRunState } from "../runs/live";

export interface QueueDone {
  scenario: string;
  exit: number | null;
  stoppedByUser: boolean;
}

export interface QueueState {
  remaining: string[];
  done: QueueDone[];
}

export const $launchQueue = atom<QueueState>({ remaining: [], done: [] });

let draining = false;

export function queueBusy(): boolean {
  return draining || $launchQueue.get().remaining.length > 0;
}

export function startQueue(scenarios: string[]) {
  if (draining || scenarios.length === 0) return;
  $launchQueue.set({ remaining: [...scenarios], done: [] });
  void drain();
}

export function stopQueue() {
  const { done } = $launchQueue.get();
  $launchQueue.set({ remaining: [], done });
  void stopRun();
}

// One scenario at a time: pop it, wait for the engine's terminal
// state, then advance — unless the user stopped, which clears
// `remaining` so nothing after the interrupted run starts.
async function drain() {
  draining = true;
  try {
    for (;;) {
      const { remaining, done } = $launchQueue.get();
      if (remaining.length === 0) return;
      const scenario = remaining[0];
      $launchQueue.set({ remaining: remaining.slice(1), done });
      await startRun(scenario);
      const ended = await waitForEnded(scenario);
      const current = $launchQueue.get();
      $launchQueue.set({
        remaining: current.remaining,
        done: [
          ...current.done,
          { scenario, exit: ended.exit, stoppedByUser: ended.stoppedByUser },
        ],
      });
      if (ended.stoppedByUser) return;
    }
  } finally {
    draining = false;
    // Fresh object so subscribers re-render with queueBusy() now false.
    const { remaining, done } = $launchQueue.get();
    $launchQueue.set({ remaining, done });
  }
}

function waitForEnded(fallbackScenario: string): Promise<QueueDone> {
  const current = $liveRun.get();
  if (current.status === "ended") {
    return Promise.resolve(toDone(current, fallbackScenario));
  }
  return new Promise((resolve) => {
    const unbind = $liveRun.subscribe((value) => {
      if (value.status !== "ended") return;
      unbind();
      resolve(toDone(value, fallbackScenario));
    });
  });
}

function toDone(
  state: Extract<LiveRunState, { status: "ended" }>,
  fallbackScenario: string,
): QueueDone {
  return {
    scenario: state.scenario || fallbackScenario,
    exit: state.exit,
    stoppedByUser: state.stoppedByUser,
  };
}
