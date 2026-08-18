import React from "react";
import ReactDOM from "react-dom/client";
import OverlayPanel from "../modules/overlay/OverlayPanel";
import { initDetect } from "../modules/detect/store";

// Subscriptions live for the app lifetime: initialize before rendering so
// StrictMode's double render can no longer double-subscribe. initDetect is
// idempotent (keyed by event name in ipc.ts), so calling it here alongside
// the popover entry is safe in this window's runtime.
initDetect();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <OverlayPanel />
  </React.StrictMode>,
);
