import "./PopoverPanel.css";
import StatusHeader from "../mlx/StatusHeader";
import DetectRow from "../detect/DetectRow";
import ChatPanel from "../chat/ChatPanel";

function PopoverPanel() {
  return (
    <div className="popover">
      <StatusHeader />
      <DetectRow />
      <ChatPanel />
    </div>
  );
}

export default PopoverPanel;
