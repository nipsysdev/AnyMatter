import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import "./OverlayRail.css";

// Icon slots for the spike rail: story #34 placed the window, story
// #10 makes it interactive. The window is a non-activating NSPanel:
// clicking a slot never ACTIVATES AnyMatter (menu bar and cmd-tab stay
// with the mail client), though a click does take window key status
// from the mail client — an accepted trade (2026-08-20) that keeps the
// UI simple: normal buttons, normal focus semantics, no forwarding.
// Spike behavior: each icon toggles its own active state and reports
// the click over IPC (logged by the Rust side) — real inbox content is
// later stories. Text input stays out of this window entirely (system
// IME layering at high window levels; see the #10 spec) — icons only.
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
