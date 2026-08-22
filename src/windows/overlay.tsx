import React from "react";
import ReactDOM from "react-dom/client";
import OverlayRail from "../modules/overlay/OverlayRail";

// Rail window entry: visibility and anchoring are Rust-driven from
// the detect feed; the slots use fire-and-forget IPC
// (rail_icon_clicked). No stores yet — real icon content arrives with
// later stories.

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <OverlayRail />
  </React.StrictMode>,
);
