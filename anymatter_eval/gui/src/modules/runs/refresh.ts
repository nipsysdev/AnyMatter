import { atom } from "nanostores";

// Bumped whenever run history may have changed (a run ended, a page
// re-entry) — list views subscribe and refetch on the new value.
export const $runsRefresh = atom(0);

export function refreshRuns() {
  $runsRefresh.set($runsRefresh.get() + 1);
}
