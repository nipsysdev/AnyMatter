import "../../styles/base.css";
import "./MainPanel.css";
import { useState } from "react";
import ChatPanel from "../chat/ChatPanel";
import StatusPill from "./StatusPill";
import SearchView from "./SearchView";
import BriefingView from "./BriefingView";
import ConversationsView from "./ConversationsView";

type ViewId = "briefing" | "conversations" | "search" | "ask";

const NAV_ITEMS: { id: ViewId; label: string }[] = [
  { id: "briefing", label: "Briefing" },
  { id: "conversations", label: "Conversations" },
  { id: "search", label: "Search" },
  { id: "ask", label: "Ask" },
];

const RESERVED_ITEMS: { label: string }[] = [
  { label: "Needs reply" },
  { label: "Action items" },
  { label: "Summaries" },
];

function MainPanel() {
  const [view, setView] = useState<ViewId>("briefing");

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
          {RESERVED_ITEMS.map((item) => (
            <button key={item.label} className="reserved" disabled title="Coming later">
              {item.label}
            </button>
          ))}
        </nav>
        <main className="content">
          {view === "briefing" && <BriefingView />}
          {view === "conversations" && <ConversationsView />}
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
