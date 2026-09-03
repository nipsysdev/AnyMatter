import "./StatusPill.css";
import { useState } from "react";
import { useStore } from "@nanostores/react";
import { $mlxStatus, type MlxStatus } from "../mlx/store";
import { $storeStatus, type StoreStatus } from "../store/store";
import DetectRow from "../detect/DetectRow";
import IngestRow from "../ingest/IngestRow";
import NoticeRow from "../store/NoticeRow";
import JobsRow from "../jobs/JobsRow";

export type PillState = { state: "ready" | "loading" | "failed"; label: string };

// Most informative composition: the mirrored message count once the
// model and store are live, otherwise the model's lifecycle state.
export function selectPill(mlx: MlxStatus | null, store: StoreStatus | null): PillState {
  if (mlx?.phase === "failed") return { state: "failed", label: "Error" };
  if (!mlx?.ready) return { state: "loading", label: "Starting" };
  if (store?.active && store.messages > 0) {
    return { state: "ready", label: `${store.messages} messages` };
  }
  return { state: "ready", label: "Ready" };
}

function StatusPill() {
  const mlx = useStore($mlxStatus);
  const store = useStore($storeStatus);
  const [open, setOpen] = useState(false);
  const pill = selectPill(mlx, store);

  return (
    <div className="status-pill">
      <button
        className="pill"
        aria-label="Status"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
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
