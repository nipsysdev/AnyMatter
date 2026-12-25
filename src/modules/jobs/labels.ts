import type { JobId } from "./store";

export const JOB_LABELS: Record<JobId, string> = {
  extraction_backfill: "Extraction",
  embedding_backfill: "Semantic index",
};
