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

// Per-slot config: `rust` slots' pressed state is Rust-owned (the
// panel can open/close from events too); `local` slots are optimistic
// placeholder toggles until their real panels land — the seam future
// panels plug into (generalize reply://state → panel://state then).
const slots: Array<{ label: string; path: ReactNode; owner: "local" | "rust" }> = [
  {
    label: "Summarize",
    owner: "local",
    path: (
      <path d="M4 6h16M4 12h16M4 18h10" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" fill="none" />
    ),
  },
  {
    label: "Actions",
    owner: "local",
    path: (
      <g stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" fill="none">
        <circle cx="12" cy="12" r="8.2" />
        <path d="M8.4 12.4l2.5 2.5 4.7-5.3" />
      </g>
    ),
  },
  {
    label: "Quick reply",
    owner: "rust",
    path: (
      <g stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" fill="none">
        <path d="M9 7L4.6 11 9 15" />
        <path d="M5 11h8.5a6 6 0 016 6v1" />
      </g>
    ),
  },
  {
    label: "Search mail",
    owner: "local",
    path: (
      <g stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" fill="none">
        <circle cx="10.8" cy="10.8" r="6" />
        <path d="M15.3 15.3L20 20" />
      </g>
    ),
  },
];

const SLOTS = slots.length;

function OverlayRail() {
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
    // All listeners share the same guard/cleanup shape; a rejected
    // listen (dev-in-browser, capability regression) logs instead of
    // silently killing event sync.
    const addListener = (name: string, handler: (e: { payload: unknown }) => void) => {
      listen(name, handler)
        .then((fn) => {
          if (disposed) fn();
          else unlisteners.push(fn);
        })
        .catch((e) => console.error(`[anymatter:overlay] listen ${name} failed`, e));
    };
    addListener("reply://state", (e) => {
      const { open, slot } = e.payload as { open: boolean; slot: number };
      setActive((prev) => prev.map((on, i) => (i === slot - 1 ? open : on)));
    });
    addListener("overlay://drag-end", () => setGripDragging(false));
    // Rust saw ANOTHER app activate: the non-key webview never
    // receives blur, so keyboard focus (and its ring) would stick on
    // the last-focused slot — drop DOM focus explicitly.
    addListener("overlay://app-deactivated", () => {
      if (
        document.activeElement instanceof HTMLElement &&
        document.activeElement !== document.body
      ) {
        document.activeElement.blur();
      }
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
    if (slots[slot - 1].owner === "local") {
      // Local visual toggle until real panels land.
      setActive((prev) => prev.map((on, i) => (i === slot - 1 ? !on : on)));
    }
    // Rust owns the reply toggle (open/close) and the slot log.
    invoke("rail_icon_clicked", { slot }).catch((e) =>
      console.error("[anymatter:overlay] rail_icon_clicked failed", e),
    );
  };

  const gripMouseDown = (e: React.MouseEvent<HTMLButtonElement>) => {
    if (e.button !== 0) return; // primary only
    setGripDragging(true);
    invoke("rail_grip_drag").catch(console.error);
  };

  // Keyboard parity with the mouse gestures: two Enter/Space presses
  // within the same 400ms window Rust uses = double-click reset;
  // arrows nudge the slide along the current axis.
  const gripKeyDown = (e: React.KeyboardEvent<HTMLButtonElement>) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      // Rust owns the 400ms window: a second press inside it completes
      // the double-click reset.
      invoke("rail_grip_drag").catch(console.error);
    } else if (e.key.startsWith("Arrow")) {
      e.preventDefault();
      const step = e.key.endsWith("Left") || e.key.endsWith("Up") ? -8 : 8;
      const dx = e.key.endsWith("Left") || e.key.endsWith("Right") ? step : 0;
      const dy = e.key.endsWith("Up") || e.key.endsWith("Down") ? step : 0;
      invoke("rail_grip_nudge", { dx, dy }).catch(console.error);
    }
  };

  return (
    <nav className="rail" aria-label="AnyMatter rail">
      {slots.map((slot, i) => (
        <button
          key={slot.label}
          type="button"
          className="rail-slot"
          data-slot={i + 1}
          aria-pressed={active[i]}
          aria-label={slot.label}
          title={slot.label}
          onClick={(e) => handleClick(i + 1, e)}
        >
          <svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true" focusable="false">
            {slot.path}
          </svg>
        </button>
      ))}
      {/* Brand cluster (2026-08-23): the AnyMatter mark + drag dots at
          the window edge (top of the vertical rail / left of the docked
          bar), OUT OF FLEX FLOW so the slot centers (SLOT_Y contract)
          stay untouched. The grip is a BUTTON (keyboard: arrows nudge,
          Enter/Space press — double-press re-anchors; the Rust side
          owns all gesture detection). The logo and dots share
          currentColor — color parity at rest; there is deliberately NO
          hover state (hover sticks in the non-key panel). */}
      <div className="rail-brand">
        <button
          type="button"
          className={`rail-grip${gripDragging ? " dragging" : ""}`}
          aria-label="Move AnyMatter"
          title="Drag to move — double-click to re-anchor"
          onMouseDown={gripMouseDown}
          onKeyDown={gripKeyDown}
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
        </button>
      </div>
    </nav>
  );
}

export default OverlayRail;
