import React from "react";
import ReactDOM from "react-dom/client";
import OverlayPanel from "../../modules/overlay/OverlayPanel";
import { initDetect } from "../../modules/detect/store";

// Subscriptions live for the app lifetime: initialize before rendering so
// StrictMode's double render cannot double-subscribe. Each Tauri window
// runs its own JS runtime, so this call is independent of the popover's
// (src/windows/popover/main.tsx); it is also idempotent per runtime,
// guarded by event name in ipc.ts.
initDetect();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <OverlayPanel />
  </React.StrictMode>,
);
