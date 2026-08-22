import React from "react";
import ReactDOM from "react-dom/client";
import OverlayRail from "../modules/overlay/OverlayRail";

// The rail (story #34 placement) is Rust-driven chrome: visibility
// and anchoring come from the detect feed on the native side. Since
// story #10 the slots are interactive and fire-and-forget IPC
// (rail_icon_clicked) — still no stores and no event subscriptions
// here; real icon content reintroduces them with later stories.
// Clicks take window key status from the mail client (accepted trade,
// see ui/overlay.rs) — AnyMatter itself never activates.

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <OverlayRail />
  </React.StrictMode>,
);
