import { useEffect, useRef } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import "./ReplyPanel.css";

// Story #37 spike: proof-of-concept text surface opened from rail
// slot 3. Takes focus deliberately (normal window level, so the IME
// candidate window layers correctly); ESC hides — blur-dismiss is
// Rust-side with a show-grace (same race treatment as the popover).
export default function ReplyPanel() {
  const ref = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    ref.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        getCurrentWindow().hide();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  return (
    <div className="reply">
      <textarea
        ref={ref}
        placeholder="Quick reply…"
        aria-label="Quick reply"
        rows={5}
      />
      <footer>ESC to dismiss</footer>
    </div>
  );
}
