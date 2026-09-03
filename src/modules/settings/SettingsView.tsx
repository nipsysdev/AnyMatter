import "./SettingsView.css";
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { COMMANDS } from "../ipc";

function SettingsView() {
  const [confirmingReset, setConfirmingReset] = useState(false);
  const [resetError, setResetError] = useState<string | null>(null);

  useEffect(() => {
    if (!confirmingReset) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setConfirmingReset(false);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [confirmingReset]);

  function onReset() {
    invoke(COMMANDS.storeReset)
      .then(() => {
        setResetError(null);
        setConfirmingReset(false);
      })
      .catch(() => setResetError("Reset failed"));
  }

  return (
    <div className="view settings-view">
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
                onClick={() => setConfirmingReset(false)}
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
              onClick={() => setConfirmingReset(true)}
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
        <span className="settings-row-title">Overlay panel</span>
        <p className="settings-row-desc">
          Show or hide the AnyMatter overlay that floats above your mail
          client.
        </p>
        <button
          className="settings-action"
          onClick={() => invoke(COMMANDS.overlayToggle).catch(() => {})}
        >
          Toggle overlay
        </button>
      </section>
      <section className="settings-row">
        <span className="settings-row-title">Quit</span>
        <p className="settings-row-desc">Exit AnyMatter and stop the local model.</p>
        <button
          className="settings-action"
          onClick={() => invoke(COMMANDS.quit).catch(() => {})}
        >
          Quit AnyMatter
        </button>
      </section>
    </div>
  );
}

export default SettingsView;
