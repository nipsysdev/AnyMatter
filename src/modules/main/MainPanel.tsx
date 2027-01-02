import "../../styles/base.css";
import "./MainPanel.css";
import { useEffect } from "react";
import { useStore } from "@nanostores/react";
import ChatPanel from "../chat/ChatPanel";
import TracePanel from "../chat/TracePanel";
import { $tracePanelOpen } from "../chat/tracePanelStore";
import AddAccountDialog from "../account/AddAccountDialog";
import {
  $accountDialog,
  $accountStatus,
  $accountStatusFailed,
  openAccountDialog,
} from "../account/store";
import SourceHandle from "./SourceHandle";

function MainPanel() {
  const account = useStore($accountStatus);
  const statusFailed = useStore($accountStatusFailed);
  const dialog = useStore($accountDialog);
  const traceOpen = useStore($tracePanelOpen);
  const blocking = account !== null && account.source === null;

  useEffect(() => {
    if ((blocking || statusFailed) && dialog === null) {
      openAccountDialog("first-run");
    }
  }, [blocking, statusFailed, dialog]);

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
          {traceOpen && <TracePanel />}
        </div>
      </div>
      {dialog !== null && (
        <AddAccountDialog mode={dialog.mode} />
      )}
    </>
  );
}

export default MainPanel;
