import type { JobProgress } from "../jobs/store";

// The dialog closes into the app when this predicate first turns true.
// "messages_read" = the import finished; indexing keeps running in the
// background with its progress on the header handle. Switching the
// constant to "index_complete" holds the dialog until the semantic
// index finishes instead.
export const ACCOUNT_CLOSE_CONDITION = "messages_read" as const;

export type AccountCloseCondition =
  | typeof ACCOUNT_CLOSE_CONDITION
  | "index_complete";

export type CloseConditionInput = {
  importDone: boolean;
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
  return input.importDone;
}
