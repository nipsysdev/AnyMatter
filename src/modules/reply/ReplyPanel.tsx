import { useEffect, useRef } from "react";
import "./ReplyPanel.css";

// Story #37: text surface opened from the rail's Quick reply toggle.
// Takes focus deliberately (normal window level, so the IME candidate
// window layers correctly). Dismissal is TOGGLES-ONLY (2026-08-23
// feedback): no ESC, no close button, no click-away — an unfocused
// panel swallows the first click/keystroke, which made both
// unreliable; the rail toggle is always available and always works.
// The panel stays attached to the rail until the toggle turns off.
export default function ReplyPanel() {
  const ref = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    ref.current?.focus();
  }, []);

  return (
    <div className="reply">
      <header className="reply-header">
        <span className="reply-title">Quick reply</span>
      </header>
      <textarea
        ref={ref}
        placeholder="Quick reply…"
        aria-label="Quick reply"
        rows={5}
      />
      <footer>Toggle the rail icon to close</footer>
    </div>
  );
}
