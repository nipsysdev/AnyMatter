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
}

export const $liveRun = atom<LiveRunState>({
  cards: [],
  pendingStart: null,
  ownedEnded: null,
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

/// The newest dead card — an abrupt end the UI surfaces once nothing
/// is live (the engine only deletes cards on a clean finish).
export function deadCard(state: LiveRunState): RunCard | null {
  return state.cards.find((card) => card.dead) ?? null;
}

export function ingestCards(cards: RunCard[]) {
  const prev = $liveRun.get();
  const pendingStart =
    prev.pendingStart !== null &&
    cards.some((card) => card.scenario === prev.pendingStart)
      ? null
      : prev.pendingStart;
  $liveRun.set({ ...prev, cards, pendingStart });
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
    // casing.
    ownedEnded: {
      exit: outcome.exit,
      stoppedByUser: outcome.stopped_by_user,
      stderrTail: outcome.stderr_tail,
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
  void refreshLiveCards().catch(() => undefined);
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

/// Returns true when the run actually initiated; false when another
/// run is already live (the queue treats that as a skip). A refused
/// start — including the backend's active-run gate — lands in
/// `ownedEnded` so the queue records the failure.
export async function startRun(scenario: string): Promise<boolean> {
  const current = $liveRun.get();
  if (displayCard(current) !== null || current.pendingStart !== null) {
    return false;
  }
  $liveRun.set({ ...current, pendingStart: scenario, ownedEnded: null });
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
  $liveRun.set({ cards: [], pendingStart: null, ownedEnded: null });
}
