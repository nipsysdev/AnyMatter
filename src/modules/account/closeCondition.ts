import type { IngestPhase } from "../ingest/store";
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
  ingestPhase: IngestPhase | null;
  ingestMessageCount: number | null;
};

export type ProgressFailureCause =
  | { kind: "mirror_sync_failed" }
  | {
      kind: "ingest_failed";
      phase: FailedIngestPhase;
    };

export const FAILED_INGEST_PHASES = [
  "error",
  "needs_permission",
  "unavailable",
] as const;

export type FailedIngestPhase = (typeof FAILED_INGEST_PHASES)[number];

function isFailedIngestPhase(
  phase: IngestPhase,
): phase is FailedIngestPhase {
  return (FAILED_INGEST_PHASES as readonly string[]).includes(phase);
}

// The first-run dialog must always have an exit: a first mirror pass
// that failed (mirror_sync error, or the source entering an ingest
// phase that cannot recover on its own) must surface instead of
// holding the progress step open forever.
export function progressFailure(
  input: CloseConditionInput,
): ProgressFailureCause | null {
  if (input.mirrorSync?.phase === "error") {
    return { kind: "mirror_sync_failed" };
  }
  if (
    input.ingestPhase !== null &&
    isFailedIngestPhase(input.ingestPhase)
  ) {
    return {
      kind: "ingest_failed",
      phase: input.ingestPhase,
    };
  }
  return null;
}

function jobFinished(job: JobProgress | null): boolean {
  return job?.phase === "done";
}

// An empty Apple Mail account never runs mirror_sync, so "reading"
// with a zero count after the first status means the source is read.
function emptyMailboxRead(input: CloseConditionInput): boolean {
  return input.ingestPhase === "reading" && input.ingestMessageCount === 0;
}

export function closeConditionMet(
  condition: AccountCloseCondition,
  input: CloseConditionInput,
): boolean {
  if (condition === "index_complete") return jobFinished(input.embedding);
  return (
    input.importDone || jobFinished(input.mirrorSync) || emptyMailboxRead(input)
  );
}
