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
        <button
          type="button"
          className={view === "settings" ? "toolbar-gear active" : "toolbar-gear"}
          aria-label="Open settings"
          onClick={() => setView("settings")}
        >
          <svg
            viewBox="0 0 24 24"
            width="14"
            height="14"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.8"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z" />
            <circle cx="12" cy="12" r="3" />
          </svg>
        </button>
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
