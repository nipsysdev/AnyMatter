import "./PopoverPanel.css";
import StatusHeader from "../mlx/StatusHeader";
import DetectRow from "../detect/DetectRow";
import IngestRow from "../ingest/IngestRow";
import JobsRow from "../jobs/JobsRow";
import NoticeRow from "../store/NoticeRow";
import ChatPanel from "../chat/ChatPanel";

function PopoverPanel() {
  return (
    <div className="popover">
      <StatusHeader />
      <DetectRow />
      <IngestRow />
      <JobsRow />
      <NoticeRow />
      <ChatPanel />
    </div>
  );
}

export default PopoverPanel;
