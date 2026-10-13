import { atom } from "nanostores";
import type { OwnedEndedOutcome } from "../engine/types";
import { $liveRun, startRun, stopRun } from "../runs/live";

export interface QueueDone {
  scenario: string;
  exit: number | null;
  stoppedByUser: boolean;
  /// True when no terminal event ever arrived (the wait bound hit).
  timedOut?: boolean;
  /// True when the scenario never started (another run held the store).
  skipped?: boolean;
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
  // Fire-and-forget by design: an IPC failure here must not reject
  // unhandled (it would crash the webview) — the stop outcome the
  // user sees comes from the stop button's own backend call.
  stopRun().catch(() => undefined);
}

// One scenario at a time: pop it, wait for the engine's terminal
// state, then advance — unless the user stopped, which clears
// `remaining` so nothing after the interrupted run starts.
async function drain() {
  draining = true;
  try {
    for (;;) {
      const { remaining, done } = $launchQueue.get();
      const scenario = remaining[0];
      if (scenario === undefined) return;
      $launchQueue.set({ remaining: remaining.slice(1), done });
      const started = await startRun(scenario);
      if (!started) {
        // Another run occupies the store (anomalous — drained from the
        // outside): record the skip and stop the queue rather than
        // attributing someone else's terminal state to this scenario.
        const stalled = $launchQueue.get();
        $launchQueue.set({
          remaining: [],
          done: [
            ...stalled.done,
            { scenario, exit: null, stoppedByUser: false, skipped: true },
          ],
        });
        return;
      }
      const ended = await waitForOwnedEnded(scenario);
      const current = $launchQueue.get();
      // A user-stopped terminal clears the queue itself: the stop may
      // have gone through the backend directly (a reloaded webview
      // never runs stopQueue), so nothing behind it may start.
      const stillQueued = ended.stoppedByUser ? [] : current.remaining;
      $launchQueue.set({
        remaining: stillQueued,
        done: [
          ...current.done,
          {
            scenario,
            exit: ended.exit,
            stoppedByUser: ended.stoppedByUser,
            timedOut: ended.timedOut,
          },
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

// A full run takes over an hour; the bound only exists so a lost
// terminal event can never latch the queue forever.
const WAIT_BOUND_MS = 6 * 60 * 60 * 1000;

function waitForOwnedEnded(fallbackScenario: string): Promise<QueueDone> {
  const current = $liveRun.get();
  if (current.ownedEnded !== null) {
    return Promise.resolve(toDone(current.ownedEnded, fallbackScenario));
  }
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      unbind();
      resolve({
        scenario: fallbackScenario,
        exit: null,
        stoppedByUser: false,
        timedOut: true,
      });
    }, WAIT_BOUND_MS);
    const unbind = $liveRun.subscribe((value) => {
      if (value.ownedEnded === null) return;
      clearTimeout(timer);
      unbind();
      resolve(toDone(value.ownedEnded, fallbackScenario));
    });
  });
}

function toDone(
  outcome: OwnedEndedOutcome,
  fallbackScenario: string,
): QueueDone {
  // The queue started this scenario itself, so its name is the run's.
  return {
    scenario: fallbackScenario,
    exit: outcome.exit,
    stoppedByUser: outcome.stoppedByUser,
  };
}
