import "../../styles/base.css";
import "./MainPanel.css";
import ChatPanel from "../chat/ChatPanel";
import StatusPill from "./StatusPill";

function MainPanel() {
  return (
    <div className="main">
      <header className="toolbar" data-tauri-drag-region>
        <span className="toolbar-title" data-tauri-drag-region>
          AnyMatter
        </span>
        <StatusPill />
      </header>
      <div className="main-body">
        <main className="content">
          <div className="view">
            <ChatPanel />
          </div>
        </main>
      </div>
    </div>
  );
}

export default MainPanel;
