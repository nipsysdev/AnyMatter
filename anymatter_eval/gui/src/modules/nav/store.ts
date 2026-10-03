import { atom } from "nanostores";

// The app is one window with seven views; navigation is a plain
// discriminated atom — no router.
export type Page =
  | { kind: "dashboard" }
  | { kind: "runs" }
  | { kind: "run"; runId: string }
  | { kind: "question"; runId: string; qid: string }
  | { kind: "compare" }
  | { kind: "launch" }
  | { kind: "flaky" };

export const $page = atom<Page>({ kind: "dashboard" });

export function go(page: Page) {
  $page.set(page);
}
