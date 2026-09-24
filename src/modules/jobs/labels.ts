import type { JobId } from "./store";

export const JOB_LABELS: Record<JobId, string> = {
  mirror_sync: "Mail mirror",
  body_backfill: "Message bodies",
  extraction_backfill: "Extraction",
  embedding_backfill: "Semantic index",
};
