import "./JobsRow.css";
import { useStore } from "@nanostores/react";
import { useEffect, useState } from "react";
import { JOB_LABELS } from "./labels";
import { $jobs, type JobProgress, type JobsStatus } from "./store";

export const DWELL_MS = 4000;

function dotState(phase: JobProgress["phase"]): "loading" | "ready" | "failed" {
  if (phase === "done") return "ready";
  if (phase === "error") return "failed";
  return "loading";
}

const frNumbers = new Intl.NumberFormat("fr");

export function selectVisibleJob(
  status: JobsStatus,
  now: number,
): JobProgress | null {
  const newestFirst = (a: JobProgress, b: JobProgress) =>
    b.updatedAtUnixMs - a.updatedAtUnixMs;
  const errors = status.jobs
    .filter((job) => job.phase === "error")
    .sort(newestFirst);
  if (errors.length > 0) return errors[0];
  const active = status.jobs
    .filter(
      (job) => job.phase === "running" || job.phase === "fetching_model",
    )
    .sort(newestFirst);
  if (active.length > 0) return active[0];
  const freshDone = status.jobs
    .filter(
      (job) => job.phase === "done" && now - job.updatedAtUnixMs <= DWELL_MS,
    )
    .sort(newestFirst);
  return freshDone[0] ?? null;
}

function nextDwellExpiryMs(
  status: JobsStatus,
  now: number,
): number | null {
  let earliest: number | null = null;
  for (const job of status.jobs) {
    if (job.phase !== "done") continue;
    if (now - job.updatedAtUnixMs > DWELL_MS) continue;
    const expiry = job.updatedAtUnixMs + DWELL_MS;
    earliest = earliest === null ? expiry : Math.min(earliest, expiry);
  }
  return earliest;
}

function modelPercent(job: JobProgress): number | null {
  const { processed: done, total } = job;
  if (typeof done !== "number" || typeof total !== "number" || total <= 0) {
    return null;
  }
  return Math.min(100, Math.max(0, Math.round((done / total) * 100)));
}

function jobLine(job: JobProgress): string {
  const label = JOB_LABELS[job.id];
  if (job.phase === "fetching_model") {
    const percent = modelPercent(job);
    return percent === null ? label : `${label} ${frNumbers.format(percent)}%`;
  }
  if (job.phase === "running" && job.total > 0) {
    return `${frNumbers.format(job.processed)} / ${frNumbers.format(job.total)} ${label}`;
  }
  if (job.phase === "done") return `${label} done`;
  if (job.phase === "error") return job.message ?? `${label} error`;
  return label;
}

function JobsRow() {
  const status = useStore($jobs);
  const [tick, reevaluate] = useState(0);
  const now = Date.now();

  // Auto-hide is level-triggered: stale done jobs are filtered at render
  // time, so the window reopened later never shows an old completion. The
  // timer re-arms on every expiry until no fresh done job remains — done
  // jobs landing less than DWELL_MS apart each get their own hide.
  useEffect(() => {
    if (status === null) return;
    const expiry = nextDwellExpiryMs(status, now);
    if (expiry === null) return;
    const timer = setTimeout(
      () => reevaluate((n) => n + 1),
      Math.max(expiry - Date.now(), 0),
    );
    return () => clearTimeout(timer);
  }, [status, tick]);

  if (status === null) return null;

  const job = selectVisibleJob(status, now);
  if (job === null) return null;

  return (
    <div className="jobs">
      <span
        className="dot"
        data-state={dotState(job.phase)}
        role="status"
        aria-label={jobLine(job)}
      />
      <span className="jobs-label">{jobLine(job)}</span>
    </div>
  );
}

export default JobsRow;
