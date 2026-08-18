import "./App.css";
import StatusHeader from "../modules/mlx/StatusHeader";
import DetectRow from "../modules/detect/DetectRow";
import ChatPanel from "../modules/chat/ChatPanel";

function App() {
  return (
    <div className="popover">
      <StatusHeader />
      <DetectRow />
      <ChatPanel />
    </div>
  );
}

export default App;
