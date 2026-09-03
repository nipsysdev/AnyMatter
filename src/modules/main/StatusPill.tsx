import "./StatusPill.css";
import { useRef } from "react";
import { useStore } from "@nanostores/react";
import { $mlxStatus, type MlxStatus } from "../mlx/store";
import { $storeStatus, type StoreStatus } from "../store/store";
import { $jobs, type JobsStatus } from "../jobs/store";
import DetectRow from "../detect/DetectRow";
import IngestRow from "../ingest/IngestRow";
import NoticeRow from "../store/NoticeRow";
import JobsRow from "../jobs/JobsRow";
import { $openMenu, toggleMenu, useMenuDismiss } from "./menus";

export type PillState = { state: "ready" | "loading" | "failed"; label: string };

// Most informative composition: the mirrored message count once the
// model and store are live, otherwise the model's lifecycle state. A
// failed background job or a recorded store error demotes an
// otherwise-ready pill to the error tint — a dead sync must not read
// as healthy.
export function selectPill(
  mlx: MlxStatus | null,
  store: StoreStatus | null,
  jobs: JobsStatus | null,
): PillState {
  if (mlx?.phase === "failed") return { state: "failed", label: "Error" };
  if (!mlx?.ready) return { state: "loading", label: "Starting" };
  const jobFailed = jobs?.jobs.some((job) => job.phase === "error");
  if (jobFailed || store?.lastError || store?.lastSyncError) {
    return { state: "failed", label: "Sync error" };
  }
  if (store?.active && store.messages > 0) {
    return { state: "ready", label: `${store.messages} messages` };
  }
  return { state: "ready", label: "Ready" };
}

function StatusPill() {
  const mlx = useStore($mlxStatus);
  const store = useStore($storeStatus);
  const jobs = useStore($jobs);
  const open = useStore($openMenu) === "status";
  const ref = useRef<HTMLDivElement>(null);
  useMenuDismiss(open, ref);
  const pill = selectPill(mlx, store, jobs);

  return (
    <div className="status-pill" ref={ref}>
      <button
        className="pill"
        aria-label="Status"
        aria-expanded={open}
        onClick={() => toggleMenu("status")}
      >
        <span className="dot" data-state={pill.state} role="status" aria-label={pill.label} />
        <span className="pill-label">{pill.label}</span>
      </button>
      {open && (
        <div className="pill-menu">
          <DetectRow />
          <IngestRow />
          <NoticeRow />
          <JobsRow />
        </div>
      )}
    </div>
  );
}

export default StatusPill;
