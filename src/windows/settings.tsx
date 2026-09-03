import "../styles/base.css";
import React from "react";
import ReactDOM from "react-dom/client";
import SettingsView from "../modules/settings/SettingsView";
import { initStore } from "../modules/store/store";

// Settings window entry: the view writes the shared store-status atom
// on reset, so the store's focus-pull init keeps that atom fresh here.

initStore();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <SettingsView />
  </React.StrictMode>,
);
