import type { JobId, JobProgress, JobsStatus } from "./store";

const SLOT_ORDER: JobId[] = [
  "mirror_sync",
  "body_backfill",
  "extraction_backfill",
  "embedding_backfill",
];

export function jobsStatus(
  slots?: Partial<Record<JobId, Partial<JobProgress>>>,
): JobsStatus {
  return {
    jobs: SLOT_ORDER.map((id) => ({
      id,
      phase: "idle",
      processed: 0,
      total: 0,
      updatedAtUnixMs: 0,
      ...slots?.[id],
    })),
  };
}
