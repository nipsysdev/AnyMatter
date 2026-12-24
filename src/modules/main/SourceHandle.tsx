import "./SourceHandle.css";
import { useStore } from "@nanostores/react";
import {
  $accountStatus,
  openAccountDialog,
} from "../account/store";
import type { AccountStatus } from "../account/ipc";
import { $jobs, type JobsStatus } from "../jobs/store";
import { $mlxStatus, type MlxStatus } from "../mlx/store";
import { $storeStatus, type StoreStatus } from "../store/store";
import { formatCount, percent } from "../../lib/format";

export type HandleState = { label: string; trailing: string | null };

const SYNC_ERROR_TRAILING = "Sync error - open for details";

// Trailing state priority: lifecycle ("Starting...") first, then any
// recorded error, then the quiet index percentage. Error and state
// text lives here. The detail rows (store notices, job progress)
// live inside the dialog the handle opens.
export function selectHandleState(
  account: AccountStatus | null,
  mlx: MlxStatus | null,
  store: StoreStatus | null,
  jobs: JobsStatus | null,
): HandleState | null {
  if (account === null || account.source === null) return null;
  const label = accountLabel(account);
  if (mlx === null || (mlx.phase !== "ready" && mlx.phase !== "failed")) {
    return { label, trailing: "Starting..." };
  }
  if (mlx.phase === "failed") {
    return { label, trailing: "Model error - open for details" };
  }
  if (jobs?.jobs.some((job) => job.phase === "error")) {
    return { label, trailing: SYNC_ERROR_TRAILING };
  }
  if (store?.lastError !== null && store?.lastError !== undefined) {
    return { label, trailing: SYNC_ERROR_TRAILING };
  }
  if (store?.lastSyncError !== null && store?.lastSyncError !== undefined) {
    return { label, trailing: SYNC_ERROR_TRAILING };
  }
  const indexJob = jobs?.jobs.find((job) => job.id === "embedding_backfill");
  if (
    indexJob !== undefined &&
    (indexJob.phase === "running" || indexJob.phase === "fetching_model") &&
    indexJob.total > 0
  ) {
    const percentValue = percent(indexJob.processed, indexJob.total);
    return { label, trailing: `Index ${formatCount(percentValue)}%` };
  }
  return { label, trailing: null };
}

function accountLabel(account: AccountStatus): string {
  const source = account.source;
  if (source === null) return "";
  return `${source.label} - ${formatCount(account.messageCount)} messages`;
}

function SourceHandle() {
  const account = useStore($accountStatus);
  const mlx = useStore($mlxStatus);
  const store = useStore($storeStatus);
  const jobs = useStore($jobs);
  const state = selectHandleState(account, mlx, store, jobs);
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
