import "../styles/base.css";
import React from "react";
import ReactDOM from "react-dom/client";
import SettingsView from "../modules/settings/SettingsView";
import { initMlx } from "../modules/mlx/store";
import { initJobs } from "../modules/jobs/store";
import { initStore } from "../modules/store/store";
import { initAccount } from "../modules/account/store";

// Subscriptions live for the app lifetime: initialize before rendering
// so StrictMode's double render cannot double-subscribe. The mail
// source section reads the same atom streams as the main window, and
// the add-account dialog runs its flow against them here too.
initMlx();
initJobs();
initStore();
initAccount();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <SettingsView />
  </React.StrictMode>,
);
