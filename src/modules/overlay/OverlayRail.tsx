import { useEffect, useState } from "react";
import type { ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import RailMark from "./RailMark";
import "./OverlayRail.css";

// Rail icon slots: story #34 placed the window, #10 made it
// interactive. The window is a non-activating NSPanel — clicking never
// activates AnyMatter (a click does take window key status; accepted,
// see ui/overlay.rs). Slots are TOOL TOGGLES (#37/#39 direction): an
// active slot shows its panel, which stays attached to the rail
// (Rust-driven follow/hide). No text input in this window (IME layers
// behind high-level windows).

// 16px line-art glyphs, SF-Symbols-flavored, colored by currentColor.
const icons: Record<number, { label: string; path: ReactNode }> = {
  1: {
    label: "Summarize",
    path: (
      <>
        <path d="M4 6h16M4 12h16M4 18h10" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" fill="none" />
      </>
    ),
  },
  2: {
    label: "Actions",
    path: (
      <g stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" fill="none">
        <circle cx="12" cy="12" r="8.2" />
        <path d="M8.4 12.4l2.5 2.5 4.7-5.3" />
      </g>
    ),
  },
  3: {
    label: "Quick reply",
    path: (
      <g stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" fill="none">
        <path d="M9 7L4.6 11 9 15" />
        <path d="M5 11h8.5a6 6 0 016 6v1" />
      </g>
    ),
  },
  4: {
    label: "Search mail",
    path: (
      <g stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" fill="none">
        <circle cx="10.8" cy="10.8" r="6" />
        <path d="M15.3 15.3L20 20" />
      </g>
    ),
  },
};

const SLOTS = 4;
// The slot whose toggle owns the reply panel (Rust: ui/reply.rs).
const REPLY_SLOT = 3;

function OverlayRail() {
  // Placeholder toggles for tools without panels yet; the reply slot's
  // pressed state is the PANEL's open state, synced from Rust events
  // (open/close can also come from ESC, close button, click-away).
  const [active, setActive] = useState<boolean[]>(() =>
    Array.from({ length: SLOTS }, () => false),
  );
  // Grip drag in flight — the ONLY state that paints the grabbing
  // look. The webview never sees the mouseup (non-key panel) and
  // hover/focus states stick, so Rust announces the drag's end.
  const [gripDragging, setGripDragging] = useState(false);

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    listen<{ open: boolean; slot: number }>("reply://state", (e) => {
      if (disposed) return;
      const { open, slot } = e.payload;
      setActive((prev) =>
        prev.map((on, i) => (i === slot - 1 ? open : on)),
      );
    }).then((fn) => {
      if (disposed) fn();
      else unlisteners.push(fn);
    });
    listen("overlay://drag-end", () => {
      if (!disposed) setGripDragging(false);
    }).then((fn) => {
      if (disposed) fn();
      else unlisteners.push(fn);
    });
    return () => {
      disposed = true;
      unlisteners.forEach((fn) => fn());
    };
  }, []);

  const handleClick = (slot: number, e: React.MouseEvent<HTMLButtonElement>) => {
    // Mouse clicks blur immediately: the webview never receives a blur
    // event when the overlay window loses key, so DOM focus (and any
    // focus styling) would stick on the last-clicked button forever.
    // e.detail > 0 = real mouse click (keyboard activation is 0 —
    // keyboard users keep focus for a11y).
    if (e.detail > 0) {
      e.currentTarget.blur();
    }
    if (slot !== REPLY_SLOT) {
      // Local visual toggle until real panels land.
      setActive((prev) => prev.map((on, i) => (i === slot - 1 ? !on : on)));
    }
    // Rust owns the reply toggle (open/close) and the slot log.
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
          aria-label={icons[i + 1].label}
          title={icons[i + 1].label}
          onClick={(e) => handleClick(i + 1, e)}
        >
          <svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true" focusable="false">
            {icons[i + 1].path}
          </svg>
        </button>
      ))}
      {/* Brand cluster (2026-08-23): the AnyMatter mark + drag dots at
          the window edge (top of the vertical rail / left of the docked
          bar), OUT OF FLEX FLOW so the slot centers (SLOT_Y contract)
          stay untouched. The WHOLE grip is the drag button — the logo
          IS draggable (press-hold anywhere on the cluster). Gestures
          are Rust-detected: drag = slide; double-mousedown =
          re-anchor. The logo is recolored to the dots' currentColor
          via a CSS mask, so hover lights both identically. */}
      <div className="rail-brand">
        <div
          className={`rail-grip${gripDragging ? " dragging" : ""}`}
          role="separator"
          aria-label="Move AnyMatter"
          title="Drag to move — double-click to re-anchor"
          onMouseDown={() => {
            setGripDragging(true);
            invoke("rail_grip_drag").catch(console.error);
          }}
        >
          <RailMark />
          <svg viewBox="0 0 10 16" width="10" height="14" aria-hidden="true" focusable="false">
            <g fill="currentColor">
              <circle cx="2" cy="2" r="1.3" />
              <circle cx="8" cy="2" r="1.3" />
              <circle cx="2" cy="8" r="1.3" />
              <circle cx="8" cy="8" r="1.3" />
              <circle cx="2" cy="14" r="1.3" />
              <circle cx="8" cy="14" r="1.3" />
            </g>
          </svg>
        </div>
      </div>
    </nav>
  );
}

export default OverlayRail;
