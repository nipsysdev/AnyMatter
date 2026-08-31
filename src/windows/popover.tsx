import React from "react";
import ReactDOM from "react-dom/client";
import PopoverPanel from "../modules/popover/PopoverPanel";
import { initMlx } from "../modules/mlx/store";
import { initDetect } from "../modules/detect/store";
import { initIngest } from "../modules/ingest/store";
import { initJobs } from "../modules/jobs/store";
import { initStore } from "../modules/store/store";

// Subscriptions live for the app lifetime: initialize before rendering
// so StrictMode's double render cannot double-subscribe.
initMlx();
initDetect();
initIngest();
initJobs();
initStore();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <PopoverPanel />
  </React.StrictMode>,
);
