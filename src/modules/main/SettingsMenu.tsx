import "./SettingsMenu.css";
import { useEffect, useRef, useState } from "react";
import { useStore } from "@nanostores/react";
import { invoke } from "@tauri-apps/api/core";
import { COMMANDS } from "../ipc";
import { $storeStatus, type StoreStatus } from "../store/store";
import { $openMenu, toggleMenu, useMenuDismiss } from "./menus";

function SettingsMenu() {
  const open = useStore($openMenu) === "settings";
  const [confirmingReset, setConfirmingReset] = useState(false);
  const [resetError, setResetError] = useState<string | null>(null);
  const ref = useRef<HTMLDivElement>(null);
  useMenuDismiss(open, ref);

  // A dismissed menu reopens on its resting state — never with the
  // destructive confirm still armed.
  useEffect(() => {
    if (!open) setConfirmingReset(false);
  }, [open]);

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
    <div className="settings" ref={ref}>
      <button
        className="gear"
        aria-label="Settings"
        aria-expanded={open}
        onClick={() => toggleMenu("settings")}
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
