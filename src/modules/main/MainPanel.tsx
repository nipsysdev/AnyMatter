import "./MainPanel.css";
import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import ChatPanel from "../chat/ChatPanel";
import StatusPill from "./StatusPill";
import SearchView from "./SearchView";
import SettingsView from "./SettingsView";
import { EVENTS } from "../ipc";

type ViewId = "briefing" | "senders" | "search" | "ask" | "settings";

const NAV_ITEMS: { id: ViewId; label: string }[] = [
  { id: "briefing", label: "Briefing" },
  { id: "senders", label: "Senders" },
  { id: "search", label: "Search" },
  { id: "ask", label: "Ask" },
  { id: "settings", label: "Settings" },
];

function MainPanel() {
  const [view, setView] = useState<ViewId>("ask");

  // The native app menu's Settings… (⌘,) arrives as settings://open.
  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    listen(EVENTS.settingsOpen, () => setView("settings"))
      .then((fn) => {
        if (disposed) fn();
        else unlisteners.push(fn);
      })
      .catch((e) =>
        console.error(`[anymatter] listen ${EVENTS.settingsOpen} failed`, e),
      );
    return () => {
      disposed = true;
      unlisteners.forEach((fn) => fn());
    };
  }, []);

  return (
    <div className="main">
      <header className="toolbar" data-tauri-drag-region>
        <span className="toolbar-title" data-tauri-drag-region>
          AnyMatter
        </span>
        <StatusPill />
      </header>
      <div className="main-body">
        <nav className="sidebar">
          {NAV_ITEMS.map((item) => (
            <button
              key={item.id}
              className={view === item.id ? "active" : ""}
              aria-current={view === item.id ? "page" : undefined}
              onClick={() => setView(item.id)}
            >
              {item.label}
            </button>
          ))}
        </nav>
        <main className="content">
          {view === "briefing" && <div className="placeholder">Briefing is coming next</div>}
          {view === "senders" && <div className="placeholder">Senders is coming next</div>}
          {view === "search" && <SearchView />}
          {view === "ask" && (
            <div className="view">
              <ChatPanel />
            </div>
          )}
          {view === "settings" && <SettingsView />}
        </main>
      </div>
    </div>
  );
}

export default MainPanel;
