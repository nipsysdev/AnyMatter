import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import "./OverlayRail.css";

// Rail icon slots: story #34 placed the window, #10 made it
// interactive. The window is a non-activating NSPanel — clicking never
// activates AnyMatter (a click does take window key status; accepted,
// see ui/overlay.rs). Spike behavior: toggle the active state and
// report the slot over IPC. No text input in this window (IME layers
// behind high-level windows).
const SLOTS = 4;

function OverlayRail() {
  // Slot 1 starts active — carries over the #34 accent visual.
  const [active, setActive] = useState<boolean[]>(() =>
    Array.from({ length: SLOTS }, (_, i) => i === 0),
  );

  const handleClick = (slot: number) => {
    setActive((prev) => prev.map((on, i) => (i === slot - 1 ? !on : on)));
    invoke("rail_icon_clicked", { slot }).catch((e) =>
      console.error("[anymatter:overlay] rail_icon_clicked failed", e),
    );
  };

  return (
    <nav className="rail" aria-label="AnyMatter rail">
      {Array.from({ length: SLOTS }, (_, i) => (
        <button
          key={i}
          type="button"
          className="rail-slot"
          data-slot={i + 1}
          aria-pressed={active[i]}
          aria-label={`Rail slot ${i + 1}`}
          onClick={() => handleClick(i + 1)}
        />
      ))}
    </nav>
  );
}

export default OverlayRail;
