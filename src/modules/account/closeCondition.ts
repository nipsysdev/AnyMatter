import type { JobProgress } from "../jobs/store";

// The dialog closes into the app when this predicate first turns true.
// "messages_read" = first mirror pass complete (Apple Mail) or the
// import finished (.mbox); indexing keeps running in the background
// with its progress on the header handle. Switching the constant to
// "index_complete" holds the dialog until the semantic index finishes
// instead — the rest of the predicate already covers it.
export const ACCOUNT_CLOSE_CONDITION = "messages_read" as const;

export type AccountCloseCondition =
  | typeof ACCOUNT_CLOSE_CONDITION
  | "index_complete";

export type CloseConditionInput = {
  importDone: boolean;
  mirrorSync: JobProgress | null;
  embedding: JobProgress | null;
};

function jobFinished(job: JobProgress | null): boolean {
  return job?.phase === "done";
}

export function closeConditionMet(
  condition: AccountCloseCondition,
  input: CloseConditionInput,
): boolean {
  if (condition === "index_complete") return jobFinished(input.embedding);
  return input.importDone || jobFinished(input.mirrorSync);
}
