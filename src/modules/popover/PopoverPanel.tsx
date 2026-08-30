import "./PopoverPanel.css";
import StatusHeader from "../mlx/StatusHeader";
import DetectRow from "../detect/DetectRow";
import IngestRow from "../ingest/IngestRow";
import ChatPanel from "../chat/ChatPanel";

function PopoverPanel() {
  return (
    <div className="popover">
      <StatusHeader />
      <DetectRow />
      <IngestRow />
      <ChatPanel />
    </div>
  );
}

export default PopoverPanel;
