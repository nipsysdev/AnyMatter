import React from "react";
import ReactDOM from "react-dom/client";
import ReplyPanel from "../modules/reply/ReplyPanel";

// Reply panel entry (story #37 spike): a text-bearing surface at
// NORMAL window level — the rail window can never host text (IME
// candidate windows layer behind high-level windows), so any text UI
// gets its own focused window, opened from a rail slot.

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <ReplyPanel />
  </React.StrictMode>,
);
