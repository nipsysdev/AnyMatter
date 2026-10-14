import { listen } from "@tauri-apps/api/event";
import { atom } from "nanostores";
import { refreshAllData } from "../data/refresh";
import { readLiveRunCards, runStart, runStop } from "../engine/client";
import type { OwnedEndedOutcome, OwnedEndedWire, RunCard } from "../engine/types";

// One engine run at a time across every starter. The card list is the
// shared whiteboard the backend republishes on every change: cards of
// this app's own spawns are "owned", every other card belongs to a
// terminal or agent start and is watch-only.
export interface LiveRunState {
  cards: RunCard[];
  /// Scenario whose spawn is in flight; set optimistically at start
  /// and cleared when the engine's first card (or an error) lands.
  pendingStart: string | null;
  /// How this app's last spawned run ended, straight from the
  /// backend's process plumbing. Survives until the next start.
  ownedEnded: OwnedEndedOutcome | null;
  /// The run id of the last alive owned card seen on the whiteboard —
  /// the run record's file stem. The engine deletes the card on a clean
  /// finish before the end event lands, so the id is remembered here
  /// to let the ended summary fetch the run's record.
  ownedRunId: string | null;
  /// Run ids the watcher has seen with a fresh heartbeat at least
  /// once. Only a card seen alive and then lost announces an abrupt
  /// end; a card already dead at first sight is a stale leftover
  /// whose history the runs list keeps.
  seenAlive: Set<string>;
}

export const $liveRun = atom<LiveRunState>({
  cards: [],
  pendingStart: null,
  ownedEnded: null,
  ownedRunId: null,
  seenAlive: new Set(),
});

export function isOwnedCard(card: RunCard): boolean {
  return card.owner === "gui";
}

/// The run the UI should show: an owned card wins over a foreign one;
/// dead cards are never shown as live.
export function displayCard(
  state: LiveRunState,
): { kind: "owned" | "foreign"; card: RunCard } | null {
  const alive = state.cards.filter((card) => !card.dead);
  const owned = alive.find(isOwnedCard);
  if (owned !== undefined) return { kind: "owned", card: owned };
  const foreign = alive.find((card) => !isOwnedCard(card));
  return foreign !== undefined ? { kind: "foreign", card: foreign } : null;
}

/// The newest dead card the watcher saw alive — an abrupt end the UI
/// surfaces once nothing is live (the engine only deletes cards on a
/// clean finish). A card already dead at first sight never surfaces:
/// no one watched that run die.
export function deadCard(state: LiveRunState): RunCard | null {
  return (
    state.cards.find(
      (card) => card.dead && state.seenAlive.has(card.run_id),
    ) ?? null
  );
}

export function ingestCards(cards: RunCard[]) {
  const prev = $liveRun.get();
  // A DEAD card must not count as the spawn's arrival: a leftover of a
  // crashed run is swept only after a day, and clearing on it would
  // kill the starting state of a genuinely new run.
  const pendingStart =
    prev.pendingStart !== null &&
    cards.some((card) => card.scenario === prev.pendingStart && !card.dead)
      ? null
      : prev.pendingStart;
  // Only an owned card names the record this app's run will write; a
  // foreign one never overwrites the memory, and a dead one is a
  // stale leftover that must never be adopted after a start reset.
  const ownedRunId =
    cards.find((card) => isOwnedCard(card) && !card.dead)?.run_id ??
    prev.ownedRunId;
  // A card with a fresh heartbeat was seen alive; only such a card
  // may later stand as the abrupt end of its run.
  const seenAlive = new Set(prev.seenAlive);
  for (const card of cards) {
    if (!card.dead) seenAlive.add(card.run_id);
  }
  $liveRun.set({ ...prev, cards, pendingStart, ownedRunId, seenAlive });
  // A foreign card that was alive and vanished finished cleanly: the
  // engine deletes its card and records the outcome itself, so the
  // GUI only refreshes its history views.
  const finishedCleanly = prev.cards.some(
    (card) =>
      !isOwnedCard(card) &&
      !card.dead &&
      !cards.some((next) => next.run_id === card.run_id),
  );
  if (finishedCleanly) void refreshAllData();
}

export function ingestOwnedEnded(outcome: OwnedEndedWire) {
  const prev = $liveRun.get();
  $liveRun.set({
    ...prev,
    // Normalize the wire shape once, here, so every reader sees one
    // casing; the run id rides along from the whiteboard memory.
    ownedEnded: {
      exit: outcome.exit,
      stoppedByUser: outcome.stopped_by_user,
      stderrTail: outcome.stderr_tail,
      runId: prev.ownedRunId,
    },
    pendingStart: null,
  });
  // A finished run changes the history every page shows.
  void refreshAllData();
}

/// One-time read for mount and reload recovery: the poller only
/// pushes changes, so a fresh webview pulls the full card list.
export async function refreshLiveCards(): Promise<void> {
  ingestCards(await readLiveRunCards());
}

/// Wire the store to the backend: an initial read plus the change
/// events. Returns the unlisten cleanup for unmount.
export function connectLiveRuns(): () => void {
  void mountReadWithRetry();
  const cards = listen<{ cards: RunCard[] }>("runs://live", (event) => {
    ingestCards(event.payload.cards);
  });
  const ownedEnded = listen<OwnedEndedWire>("runs://owned-ended", (event) => {
    ingestOwnedEnded(event.payload);
  });
  return () => {
    void Promise.all([cards, ownedEnded]).then(([unCards, unOwned]) => {
      unCards();
      unOwned();
    });
  };
}

// The event stream only reports changes from connect onward, so a
// failed initial read can never be backfilled: a card that stays
// alive the whole time would never be marked seen-alive, and its
// later death would go unannounced. Retry the read a few times with
// a short delay, then give up quietly — a later event or a reload
// recovers the rest.
const MOUNT_READ_ATTEMPTS = 3;
const MOUNT_READ_RETRY_MS = 500;

async function mountReadWithRetry(): Promise<void> {
  for (let attempt = 0; attempt < MOUNT_READ_ATTEMPTS; attempt += 1) {
    try {
      await refreshLiveCards();
      return;
    } catch {
      await new Promise<void>((resolve) =>
        setTimeout(resolve, MOUNT_READ_RETRY_MS),
      );
    }
  }
}

/// Returns true when the run actually initiated; false when another
/// run is already live (the queue treats that as a skip). A refused
/// start — including the backend's active-run gate — lands in
/// `ownedEnded` so the queue records the failure.
export async function startRun(scenario: string): Promise<boolean> {
  const current = $liveRun.get();
  if (displayCard(current) !== null || current.pendingStart !== null) {
    return false;
  }
  $liveRun.set({
    ...current,
    pendingStart: scenario,
    ownedEnded: null,
    // The next card belongs to the new run; the old id must never
    // pose as its record.
    ownedRunId: null,
  });
  try {
    await runStart(scenario);
    return true;
  } catch (error) {
    $liveRun.set({
      ...$liveRun.get(),
      pendingStart: null,
      ownedEnded: {
        exit: null,
        stoppedByUser: false,
        stderrTail: error instanceof Error ? error.message : String(error),
        runId: null,
      },
    });
    return true;
  }
}

// No store latch: the card vanishes (or goes dead) when the process
// ends, and a second stop is a harmless backend no-op.
export async function stopRun(): Promise<void> {
  await runStop();
}

export function resetLiveRun() {
  $liveRun.set({
    cards: [],
    pendingStart: null,
    ownedEnded: null,
    ownedRunId: null,
    seenAlive: new Set(),
  });
}
