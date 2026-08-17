import {
  useEffect,
  useRef,
  useState,
  type ChangeEvent,
  type KeyboardEvent,
} from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import "./App.css";

type Phase = "not_started" | "starting" | "ready" | "failed";

type MlxStatus = {
  ready: boolean;
  base_url: string | null;
  phase: Phase;
  detail: string;
};

type ChatEvent =
  | { event: "delta"; data: { text: string } }
  | { event: "done"; data: { text: string } };

type DetectPhase = "off" | "needs_permission" | "watching";

type DetectFrame = {
  x: number;
  y: number;
  width: number;
  height: number;
};

type DetectStatus = {
  phase: DetectPhase;
  detected: boolean;
  appName: string | null;
  bundleId: string | null;
  kind: "apple_mail" | "outlook" | "gmail_browser" | null;
  frame: DetectFrame | null;
};

function toError(e: unknown): string {
  if (e instanceof Error) return e.message;
  if (typeof e === "string") return e;
  try {
    return JSON.stringify(e);
  } catch {
    return String(e);
  }
}

function App() {
  const [status, setStatus] = useState<MlxStatus | null>(null);
  const [detect, setDetect] = useState<DetectStatus | null>(null);
  const [prompt, setPrompt] = useState("");
  const [reply, setReply] = useState("");
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    let unlisten: UnlistenFn | undefined;
    let cancelled = false;
    let gotEvent = false;

    // Cleanup can run before `listen` resolves (e.g. React StrictMode in dev):
    // if so, tear the subscription down as soon as it arrives.
    listen<MlxStatus>("mlx://status", (e) => {
      gotEvent = true;
      if (!cancelled) setStatus(e.payload);
    }).then((u) => {
      if (cancelled) {
        u();
      } else {
        unlisten = u;
      }
    });

    // Initial one-shot; ignore it if an event has already given us fresher state.
    invoke<MlxStatus>("mlx_status").then((s) => {
      if (!cancelled && !gotEvent) setStatus(s);
    });

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    let unlisten: UnlistenFn | undefined;
    let cancelled = false;
    let gotEvent = false;

    // Same StrictMode-safe pattern as the MLX effect above.
    listen<DetectStatus>("detect://status", (e) => {
      gotEvent = true;
      if (!cancelled) setDetect(e.payload);
    }).then((u) => {
      if (cancelled) {
        u();
      } else {
        unlisten = u;
      }
    });

    invoke<DetectStatus>("detect_status")
      .then((s) => {
        if (!cancelled && !gotEvent) setDetect(s);
      })
      .catch(() => {});

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  async function send() {
    const p = prompt.trim();
    if (!p || sending) return;
    setPrompt(""); // clear immediately — the message is captured in `p`
    setSending(true);
    setError(null);
    setReply("");
    const onEvent = new Channel<ChatEvent>();
    onEvent.onmessage = (msg) => {
      if (msg.event === "delta") setReply((r) => r + msg.data.text);
      else setReply(msg.data.text);
    };
    try {
      await invoke<string>("mlx_chat", { prompt: p, onEvent });
    } catch (e) {
      setError(toError(e));
    } finally {
      setSending(false);
      inputRef.current?.focus();
    }
  }

  function onKey(e: KeyboardEvent<HTMLInputElement>) {
    // Enter sends; guard against IME composition confirmations.
    if (e.key === "Enter" && !e.nativeEvent.isComposing) {
      e.preventDefault();
      send();
    }
  }

  function onChange(e: ChangeEvent<HTMLInputElement>) {
    setPrompt(e.currentTarget.value);
    if (error) setError(null);
  }

  const ready = !!status?.ready;
  const failed = status?.phase === "failed";
  const dotState = ready ? "ready" : failed ? "failed" : "loading";
  const dotLabel = ready ? "Ready" : failed ? "Error" : "Starting";

  const detectWatching = detect?.phase === "watching";
  const detectLabel =
    detectWatching && detect?.detected && detect?.frame
      ? `${detect.appName} · ${Math.round(detect.frame.x)},${Math.round(detect.frame.y)} ${Math.round(detect.frame.width)}×${Math.round(detect.frame.height)}`
      : "No email client frontmost";

  return (
    <div className="popover">
      <header className="top">
        <span className="dot" data-state={dotState} role="status" aria-label={dotLabel} />
        <span className="title">AnyMatter</span>
        <button className="quit" onClick={() => invoke("quit").catch(() => {})}>
          Quit
        </button>
      </header>

      {detect === null ? null : detect?.phase === "needs_permission" ? (
        <div className="detect">
          <span className="detect-label">Needs Accessibility permission</span>
          <button
            className="detect-open"
            onClick={() =>
              invoke("open_accessibility_settings").catch(console.error)
            }
          >
            Open Settings
          </button>
        </div>
      ) : detectWatching ? (
        <div className="detect">
          <span
            className="dot"
            data-state={detect?.detected ? "ready" : "loading"}
            role="status"
            aria-label={detect?.detected ? "Mail client detected" : "No mail client"}
          />
          <span className="detect-label">{detectLabel}</span>
        </div>
      ) : (
        <div className="detect">
          <button
            className="detect-start"
            onClick={() => invoke("detect_start").catch(console.error)}
          >
            Detect mail app
          </button>
        </div>
      )}

      {!ready && !failed && (
        <div className="progress">
          <div className="spinner" />
          <div className="progress-text">
            {status?.detail ?? "Starting…"}
          </div>
        </div>
      )}

      {failed && (
        <div className="progress">
          <div className="progress-text err">{status?.detail ?? "Failed"}</div>
        </div>
      )}

      {ready && (
        <>
          <div className="response">
            {error ? (
              <span className="err">{error}</span>
            ) : reply ? (
              reply
            ) : sending ? (
              <span className="muted">…</span>
            ) : (
              <span className="muted">Ask me anything.</span>
            )}
          </div>
          {reply && sending && <div className="generating">Generating…</div>}
          <div className="input-row">
            <input
              ref={inputRef}
              value={prompt}
              onChange={onChange}
              onKeyDown={onKey}
              placeholder="Message…  (⌘↵)"
              autoFocus
            />
            <button
              className="send"
              onClick={send}
              disabled={sending || !prompt.trim()}
              aria-label="Send"
            >
              ➤
            </button>
          </div>
        </>
      )}
    </div>
  );
}

export default App;
