import "../../styles/base.css";
import "./MainPanel.css";
import { useEffect } from "react";
import { useStore } from "@nanostores/react";
import ChatPanel from "../chat/ChatPanel";
import AddAccountDialog from "../account/AddAccountDialog";
import {
  $accountDialog,
  $accountStatus,
  openAccountDialog,
} from "../account/store";
import SourceHandle from "./SourceHandle";

function MainPanel() {
  const account = useStore($accountStatus);
  const dialog = useStore($accountDialog);
  const blocking = account !== null && account.source === null;

  useEffect(() => {
    if (blocking && dialog === null) openAccountDialog("first-run");
  }, [blocking, dialog]);

  return (
    <>
      <div className="main" aria-hidden={dialog !== null || undefined}>
        <header className="toolbar" data-tauri-drag-region>
          <span className="toolbar-title" data-tauri-drag-region>
            AnyMatter
          </span>
          <SourceHandle />
        </header>
        <div className="main-body">
          <main className="content">
            <div className="view">
              <ChatPanel />
            </div>
          </main>
        </div>
      </div>
      {dialog !== null && (
        <AddAccountDialog mode={dialog.mode} />
      )}
    </>
  );
}

export default MainPanel;
