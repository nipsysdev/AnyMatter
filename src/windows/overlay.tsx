import React from "react";
import ReactDOM from "react-dom/client";
import OverlayRail from "../modules/overlay/OverlayRail";

// The rail (story #34) is pure Rust-driven chrome for now: visibility
// and anchoring come from the detect feed on the native side, and the
// placeholder slots consume no state — so this window starts no stores
// and no IPC subscriptions. Real icon content reintroduces them with
// the #10 re-scope.

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <OverlayRail />
  </React.StrictMode>,
);
