import { atom } from "nanostores";
import { loadDashboard } from "../dashboard/store";
import { loadLaunch } from "../launch/store";
import { loadRunsList } from "../runs/list-store";
import { loadCompareRuns } from "../compare/store";
import { loadFlaky } from "../flaky/store";

// How many refreshes are in flight; the toolbar shows its indicator
// whenever this is above zero.
export const $refreshing = atom(0);

const LOADERS = [loadDashboard, loadLaunch, loadRunsList, loadCompareRuns, loadFlaky];

/// Fetch every page's data at once. Used at app start (so the first
/// visit to any page is already warm), whenever a run ends (history
/// changed under every view), and from the toolbar's refresh button.
/// Loaders update their stores in place: a refresh — notably the one
/// a stop triggers — must never reset a populated page to its
/// cold-start loading state, which reads as a full reload.
export async function refreshAllData() {
  $refreshing.set($refreshing.get() + 1);
  try {
    await Promise.allSettled(LOADERS.map((load) => load()));
  } finally {
    $refreshing.set(Math.max(0, $refreshing.get() - 1));
  }
}
