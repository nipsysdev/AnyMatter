import "./OverlayPanel.css";
import { useStore } from "@nanostores/react";
import { $overlaySummary } from "./store";

function OverlayPanel() {
  const summary = useStore($overlaySummary);

  const dotState =
    summary.badge === "waiting" || summary.badge === "off" || summary.badge === "permission"
      ? summary.badge
      : "watching";

  return (
    <div className="overlay">
      <div className="overlay-brand">
        <span className="overlay-wordmark">AnyMatter</span>
        <span
          className="overlay-dot"
          data-state={dotState}
          role="status"
          aria-label={`Detection: ${summary.badge}`}
        />
      </div>
      <strong className="overlay-badge">{summary.badge}</strong>
      {summary.detail !== null && (
        <span className="overlay-detail">{summary.detail}</span>
      )}
      {summary.frameText !== null && (
        <span className="overlay-frame">{summary.frameText}</span>
      )}
    </div>
  );
}

export default OverlayPanel;
