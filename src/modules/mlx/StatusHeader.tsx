import "./StatusHeader.css";
import { useStore } from "@nanostores/react";
import { invoke } from "@tauri-apps/api/core";
import { COMMANDS } from "../ipc";
import { $mlxStatus } from "./store";

function StatusHeader() {
  const status = useStore($mlxStatus);

  const ready = !!status?.ready;
  const failed = status?.phase === "failed";
  const dotState = ready ? "ready" : failed ? "failed" : "loading";
  const dotLabel = ready ? "Ready" : failed ? "Error" : "Starting";

  return (
    <header className="top">
      <span className="dot" data-state={dotState} role="status" aria-label={dotLabel} />
      <span className="title">AnyMatter</span>
      <button className="quit" onClick={() => invoke(COMMANDS.quit).catch(() => {})}>
        Quit
      </button>
    </header>
  );
}

export default StatusHeader;
