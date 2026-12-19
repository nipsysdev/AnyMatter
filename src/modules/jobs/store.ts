import { atom } from "nanostores";
import { COMMANDS, EVENTS, initStatusStream } from "../ipc";

export type JobId =
  | "mirror_sync"
  | "body_backfill"
  | "extraction_backfill"
  | "embedding_backfill";

export type JobPhase = "idle" | "running" | "fetching_model" | "done" | "error";

export type JobProgress = {
  id: JobId;
  phase: JobPhase;
  processed: number;
  total: number;
  updatedAtUnixMs: number;
  message?: string;
};

export type JobsStatus = { jobs: JobProgress[] };

export const $jobs = atom<JobsStatus | null>(null);

export function findJob(
  status: JobsStatus | null,
  id: JobId,
): JobProgress | null {
  return status?.jobs.find((job) => job.id === id) ?? null;
}

export function resetJobs(): void {
  $jobs.set(null);
}

export function initJobs(): void {
  initStatusStream(EVENTS.jobsStatus, COMMANDS.jobsStatus, $jobs);
}
