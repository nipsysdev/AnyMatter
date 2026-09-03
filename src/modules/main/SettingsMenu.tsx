import "./SettingsMenu.css";
import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { COMMANDS } from "../ipc";
import { $storeStatus, type StoreStatus } from "../store/store";

function SettingsMenu() {
  const [open, setOpen] = useState(false);
  const [confirmingReset, setConfirmingReset] = useState(false);
  const [resetError, setResetError] = useState<string | null>(null);

  function onReset() {
    invoke<StoreStatus>(COMMANDS.storeReset)
      .then((status) => {
        $storeStatus.set(status);
        setResetError(null);
        setConfirmingReset(false);
      })
      .catch(() => setResetError("Reset failed"));
  }

  return (
    <div className="settings">
      <button
        className="gear"
        aria-label="Settings"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        ⚙
      </button>
      {open && (
        <div className="settings-menu">
          {confirmingReset ? (
            <div className="settings-confirm">
              <span className="settings-confirm-text">Wipe mirror and ledger?</span>
              <div className="settings-confirm-row">
                <button className="settings-item danger" onClick={onReset}>
                  Confirm
                </button>
                <button
                  className="settings-item"
                  onClick={() => setConfirmingReset(false)}
                >
                  Cancel
                </button>
              </div>
            </div>
          ) : (
            <button
              className="settings-item"
              onClick={() => setConfirmingReset(true)}
            >
              Reset local data
            </button>
          )}
          <button
            className="settings-item"
            onClick={() => invoke(COMMANDS.overlayToggle).catch(() => {})}
          >
            Toggle overlay
          </button>
          <button
            className="settings-item"
            onClick={() => invoke(COMMANDS.quit).catch(() => {})}
          >
            Quit AnyMatter
          </button>
          {resetError && <span className="settings-error">{resetError}</span>}
        </div>
      )}
    </div>
  );
}

export default SettingsMenu;
