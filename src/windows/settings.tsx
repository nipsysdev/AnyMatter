import "../styles/base.css";
import React from "react";
import ReactDOM from "react-dom/client";
import SettingsView from "../modules/settings/SettingsView";
import { initMlx } from "../modules/mlx/store";
import { initJobs } from "../modules/jobs/store";
import { initStore } from "../modules/store/store";
import { initAccount } from "../modules/account/store";

// Init before render: StrictMode's double render must not double-subscribe.
initMlx();
initJobs();
initStore();
initAccount();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <SettingsView />
  </React.StrictMode>,
);
