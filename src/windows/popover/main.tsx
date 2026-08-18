import React from "react";
import ReactDOM from "react-dom/client";
import PopoverPanel from "../../modules/popover/PopoverPanel";
import { initMlx } from "../../modules/mlx/store";
import { initDetect } from "../../modules/detect/store";

// Subscriptions live for the app lifetime: initialize before rendering so
// StrictMode's double render can no longer double-subscribe.
initMlx();
initDetect();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <PopoverPanel />
  </React.StrictMode>,
);
