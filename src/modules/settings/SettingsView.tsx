import "./SettingsView.css";
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useStore } from "@nanostores/react";
import AddAccountDialog from "../account/AddAccountDialog";
import {
  $accountDialog,
  $accountStatus,
  openAccountDialog,
} from "../account/store";
import { $jobs } from "../jobs/store";
import { $mlxStatus } from "../mlx/store";
import { $storeStatus } from "../store/store";
import { selectPopoverStatus } from "../main/SourceHandle";
import { formatCount } from "../../lib/format";
import { COMMANDS } from "../ipc";

// The section's standing explanation, shown to the letter.
const SINGLE_SOURCE_NOTE =
  "AnyMatter works with a single mail source; choosing another replaces it, and the derived data is reset";

// The mail source section reads the same atom streams as the main
// window and reuses the header popover's status selection. No ETA
// window is kept here, so a running job degrades to the plain
// progress line — the honest count without a frozen estimate.
function MailSourceSection() {
  const account = useStore($accountStatus);
  const mlx = useStore($mlxStatus);
  const store = useStore($storeStatus);
  const jobs = useStore($jobs);

  const source = account?.source ?? null;
  const messageCount = account?.messageCount ?? 0;
  let sourceLine: string;
  if (source !== null) {
    sourceLine = `${source.label} - ${formatCount(messageCount)} messages`;
  } else if (account === null) {
    sourceLine = "Checking the mail source…";
  } else {
    sourceLine = "No mail source yet.";
  }
  // No ETA samples are kept here, so the timestamp never carries
  // weight: with empty samples the selection degrades to the plain
  // progress line on its own.
  const status =
    account !== null && source !== null
      ? selectPopoverStatus(mlx, store, jobs, [], 0)
      : null;

  return (
    <section className="settings-row">
      <span className="settings-row-title">Mail source</span>
      {source?.address != null && (
        <p className="settings-row-desc settings-owner-address">{source.address}</p>
      )}
      <p className="settings-row-desc">{sourceLine}</p>
      {status !== null && (
        <p className="settings-row-desc" data-status={status.kind}>
          {status.text}
        </p>
      )}
      <p className="settings-row-desc">{SINGLE_SOURCE_NOTE}</p>
      {account !== null && (
        <button
          className="settings-action"
          onClick={() => {
            openAccountDialog(source === null ? "first-run" : "switcher");
          }}
        >
          {source === null ? "Add source…" : "Replace source…"}
        </button>
      )}
    </section>
  );
}

function SettingsView() {
  const dialog = useStore($accountDialog);
  const [confirmingReset, setConfirmingReset] = useState(false);
  const [resetError, setResetError] = useState<string | null>(null);

  useEffect(() => {
    if (!confirmingReset) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setConfirmingReset(false);
    };
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("keydown", onKey);
    };
  }, [confirmingReset]);

  function onReset() {
    invoke(COMMANDS.storeReset)
      .then(() => {
        setResetError(null);
        setConfirmingReset(false);
      })
      .catch(() => {
        setResetError("Reset failed");
      });
  }

  return (
    <div className="view settings-view">
      <MailSourceSection />
      <section className="settings-row">
        {confirmingReset ? (
          <>
            <span className="settings-row-title">Wipe mirror and ledger?</span>
            <div className="settings-confirm-row">
              <button className="settings-action danger" onClick={onReset}>
                Confirm
              </button>
              <button
                className="settings-action"
                autoFocus
                onClick={() => {
                  setConfirmingReset(false);
                }}
              >
                Cancel
              </button>
            </div>
          </>
        ) : (
          <>
            <span className="settings-row-title">Reset local data</span>
            <p className="settings-row-desc">
              Wipes the mirrored mail and the classification ledger, then
              re-syncs from your mail client.
            </p>
            <button
              className="settings-action danger"
              onClick={() => {
                setConfirmingReset(true);
              }}
            >
              Reset…
            </button>
          </>
        )}
        {resetError && (
          <span role="alert" className="settings-error">
            {resetError}
          </span>
        )}
      </section>
      <section className="settings-row">
        <span className="settings-row-title">Quit</span>
        <p className="settings-row-desc">Exit AnyMatter and stop the local model.</p>
        <button
          className="settings-action"
          onClick={() => {
            invoke(COMMANDS.quit).catch(() => {});
          }}
        >
          Quit AnyMatter
        </button>
      </section>
      {dialog !== null && <AddAccountDialog mode={dialog.mode} />}
    </div>
  );
}

export default SettingsView;
