import "./MainPanel.css";
import { useState } from "react";
import ChatPanel from "../chat/ChatPanel";
import StatusPill from "./StatusPill";
import SettingsMenu from "./SettingsMenu";
import SearchView from "./SearchView";

type ViewId = "briefing" | "senders" | "search" | "ask";

const NAV_ITEMS: { id: ViewId; label: string }[] = [
  { id: "briefing", label: "Briefing" },
  { id: "senders", label: "Senders" },
  { id: "search", label: "Search" },
  { id: "ask", label: "Ask" },
];

function MainPanel() {
  const [view, setView] = useState<ViewId>("ask");

  return (
    <div className="main">
      <header className="toolbar" data-tauri-drag-region>
        <span className="toolbar-title" data-tauri-drag-region>
          AnyMatter
        </span>
        <StatusPill />
        <SettingsMenu />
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
        </main>
      </div>
    </div>
  );
}

export default MainPanel;
