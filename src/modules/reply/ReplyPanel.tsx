import { useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import "./ReplyPanel.css";

// Story #37: text surface opened from the rail's Quick reply toggle.
// Takes focus deliberately (normal window level, so the IME candidate
// window layers correctly). ALL dismiss paths (ESC, close button,
// click-away) funnel through the Rust close_reply_panel command so the
// rail toggle and the wanted-flag stay in sync — never hide the window
// directly from JS.
export default function ReplyPanel() {
  const ref = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    ref.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        invoke("close_reply_panel").catch(console.error);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  return (
    <div className="reply">
      <header className="reply-header">
        <span className="reply-title">Quick reply</span>
        <button
          type="button"
          className="reply-close"
          aria-label="Close panel"
          title="Close"
          onClick={() => invoke("close_reply_panel").catch(console.error)}
        >
          <svg viewBox="0 0 12 12" width="11" height="11" aria-hidden="true">
            <path
              d="M2.5 2.5l7 7M9.5 2.5l-7 7"
              stroke="currentColor"
              strokeWidth="1.6"
              strokeLinecap="round"
              fill="none"
            />
          </svg>
        </button>
      </header>
      <textarea
        ref={ref}
        placeholder="Quick reply…"
        aria-label="Quick reply"
        rows={5}
      />
      <footer>ESC or click away to dismiss</footer>
    </div>
  );
}
