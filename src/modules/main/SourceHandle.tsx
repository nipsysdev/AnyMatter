import "./SourceHandle.css";
import { useStore } from "@nanostores/react";
import {
  $accountStatus,
  openAccountDialog,
} from "../account/store";
import type { AccountStatus } from "../account/ipc";
import { $ingestStatus, type IngestStatus } from "../ingest/store";
import { $jobs, type JobsStatus } from "../jobs/store";
import { $mlxStatus, type MlxStatus } from "../mlx/store";
import { $storeStatus, type StoreStatus } from "../store/store";
import { formatCount } from "../../lib/format";

export type HandleState = { label: string; trailing: string | null };

// Trailing state priority: lifecycle ("Starting...") first, then any
// recorded error, then the quiet index percentage. Everything the old
// status pill exposed stays reachable through the handle: error and
// state text lives here, the detail rows (ingest phases, store
// notices, job progress) live inside the dialog the handle opens.
export function selectHandleState(
  account: AccountStatus | null,
  ingest: IngestStatus | null,
  mlx: MlxStatus | null,
  store: StoreStatus | null,
  jobs: JobsStatus | null,
): HandleState | null {
  if (account === null || account.source === null) return null;
  const label = accountLabel(account, ingest);
  if (mlx === null || (mlx.phase !== "ready" && mlx.phase !== "failed")) {
    return { label, trailing: "Starting..." };
  }
  if (mlx.phase === "failed") {
    return { label, trailing: "Model error - open for details" };
  }
  if (jobs?.jobs.some((job) => job.phase === "error")) {
    return { label, trailing: "Sync error - open for details" };
  }
  if (store?.lastError !== null && store?.lastError !== undefined) {
    return { label, trailing: "Sync error - open for details" };
  }
  if (store?.lastSyncError !== null && store?.lastSyncError !== undefined) {
    return { label, trailing: "Sync error - open for details" };
  }
  if (ingest?.phase === "needs_permission") {
    return { label, trailing: "Full Disk Access needed" };
  }
  if (
    ingest?.phase === "unavailable" ||
    ingest?.phase === "error"
  ) {
    return { label, trailing: "Sync error - open for details" };
  }
  const indexJob = jobs?.jobs.find((job) => job.id === "embedding_backfill");
  if (
    indexJob !== undefined &&
    (indexJob.phase === "running" || indexJob.phase === "fetching_model") &&
    indexJob.total > 0
  ) {
    const percent = Math.min(
      100,
      Math.max(0, Math.round((indexJob.processed / indexJob.total) * 100)),
    );
    return { label, trailing: `Index ${formatCount(percent)}%` };
  }
  return { label, trailing: null };
}

function accountLabel(account: AccountStatus, ingest: IngestStatus | null): string {
  const source = account.source;
  if (source === null) return "";
  const count =
    source.kind === "apple" && ingest !== null && ingest.messageCount > 0
      ? ingest.messageCount
      : account.messageCount;
  return `${source.label} - ${formatCount(count)} messages`;
}

function SourceHandle() {
  const account = useStore($accountStatus);
  const ingest = useStore($ingestStatus);
  const mlx = useStore($mlxStatus);
  const store = useStore($storeStatus);
  const jobs = useStore($jobs);
  const state = selectHandleState(account, ingest, mlx, store, jobs);
  if (state === null) return null;

  return (
    <div className="source-handle">
      <button
        type="button"
        className="source-handle-button"
        aria-haspopup="dialog"
        onClick={() => {
          openAccountDialog("switcher");
        }}
      >
        <span className="source-handle-name">{state.label}</span>
        {state.trailing !== null && (
          <span className="source-handle-trailing">{state.trailing}</span>
        )}
      </button>
    </div>
  );
}

export default SourceHandle;
