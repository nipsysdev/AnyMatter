import "../styles/base.css";
import React from "react";
import ReactDOM from "react-dom/client";
import SettingsView from "../modules/settings/SettingsView";

// Settings window entry: the view only invokes commands — no atom
// streams, so there is nothing to initialize.

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <SettingsView />
  </React.StrictMode>,
);
