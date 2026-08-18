import "./DetectRow.css";
import { useStore } from "@nanostores/react";
import { $detectStatus, openSettings, startDetection } from "./store";

function DetectRow() {
  const detect = useStore($detectStatus);

  if (detect === null) return null;

  const detectWatching = detect.phase === "watching";
  const detectLabel =
    detectWatching && detect.detected && detect.frame
      ? `${detect.appName} · ${Math.round(detect.frame.x)},${Math.round(detect.frame.y)} ${Math.round(detect.frame.width)}×${Math.round(detect.frame.height)}`
      : "No email client frontmost";

  if (detect.phase === "needs_permission") {
    return (
      <div className="detect">
        <span className="detect-label">Needs Accessibility permission</span>
        <button className="detect-open" onClick={openSettings}>
          Open Settings
        </button>
      </div>
    );
  }

  if (detectWatching) {
    return (
      <div className="detect">
        <span
          className="dot"
          data-state={detect.detected ? "ready" : "loading"}
          role="status"
          aria-label={detect.detected ? "Mail client detected" : "No mail client"}
        />
        <span className="detect-label">{detectLabel}</span>
      </div>
    );
  }

  return (
    <div className="detect">
      <button className="detect-start" onClick={startDetection}>
        Detect mail app
      </button>
    </div>
  );
}

export default DetectRow;
