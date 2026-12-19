import React from "react";
import ReactDOM from "react-dom/client";
import MainPanel from "../modules/main/MainPanel";
import { initMlx } from "../modules/mlx/store";
import { initIngest } from "../modules/ingest/store";
import { initJobs } from "../modules/jobs/store";
import { initStore } from "../modules/store/store";
import { initAccount } from "../modules/account/store";

// Subscriptions live for the app lifetime: initialize before rendering
// so StrictMode's double render cannot double-subscribe.
initMlx();
initIngest();
initJobs();
initStore();
initAccount();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <MainPanel />
  </React.StrictMode>,
);
