import "./ChatPanel.css";
import { useEffect, useRef, type ChangeEvent, type KeyboardEvent } from "react";
import { useStore } from "@nanostores/react";
import { $mlxStatus } from "../mlx/store";
import {
  $error,
  $form,
  $greeting,
  $input,
  $phase,
  $reply,
  $sending,
  $statusText,
  loadGreeting,
  send,
  setInput,
  stop,
} from "./store";
import AnswerFormView from "./AnswerFormView";

function GreetingBlock() {
  const greeting = useStore($greeting);
  if (!greeting) return <span className="muted">Ask about your mail.</span>;
  return (
    <div className="greeting">
      <span className="muted">Ask about your mail.</span>
      <div className="examples">
        {greeting.examples.map((example) => (
          <button
            key={example}
            className="example"
            onClick={() => setInput(example)}
          >
            {example}
          </button>
        ))}
      </div>
      <span className="privacy-line">{greeting.privacyLine}</span>
    </div>
  );
}

function ChatPanel() {
  const status = useStore($mlxStatus);
  const input = useStore($input);
  const reply = useStore($reply);
  const sending = useStore($sending);
  const error = useStore($error);
  const phase = useStore($phase);
  const statusText = useStore($statusText);
  const form = useStore($form);
  const inputRef = useRef<HTMLInputElement>(null);

  const ready = !!status?.ready;
  const failed = status?.phase === "failed";
  const waking = !ready && !failed;

  useEffect(() => {
    if (ready) void loadGreeting();
  }, [ready]);

  // The input stays focusable while the model wakes so a draft can be
  // typed early; focus returns once the model is ready.
  useEffect(() => {
    if (ready) inputRef.current?.focus();
  }, [ready]);

  // Focus-after-settle is a DOM concern: it stays out of the store.
  function onSend() {
    send().finally(() => inputRef.current?.focus());
  }

  // Escape stops an in-flight ask from anywhere in the panel, not
  // just while the input holds focus.
  useEffect(() => {
    function onKey(e: globalThis.KeyboardEvent) {
      if (e.key === "Escape" && $sending.get()) {
        e.preventDefault();
        void stop();
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  function onKey(e: KeyboardEvent<HTMLInputElement>) {
    // Enter sends once the model is ready; guard against IME
    // composition confirmations.
    if (!ready) return;
    if (e.key === "Enter" && !e.nativeEvent.isComposing) {
      e.preventDefault();
      onSend();
    }
  }

  function onChange(e: ChangeEvent<HTMLInputElement>) {
    setInput(e.currentTarget.value);
  }

  return (
    <>
      {failed && (
        <div className="progress">
          <div className="progress-text err">{status?.detail ?? "Failed"}</div>
        </div>
      )}

      {(ready || waking || failed) && (
        <>
          <div className="response">
            {error ? (
              <div className="err">
                <div>{error.sentence}</div>
                {error.action && <div className="err-action">{error.action}</div>}
              </div>
            ) : form ? (
              <AnswerFormView form={form} doneText={reply} />
            ) : reply ? (
              reply
            ) : sending && statusText ? (
              <span className="muted">{statusText}</span>
            ) : sending && phase === "searching_mail" ? (
              <span className="muted">Looking through what I know…</span>
            ) : sending ? (
              <span className="muted">…</span>
            ) : failed ? null : (
              <GreetingBlock />
            )}
          </div>
          {reply && !form && sending && (
            <div className="generating" role="status">
              {statusText ?? "Generating…"}
            </div>
          )}
          {waking && !sending && (
            <div className="generating" role="status">
              {status?.detail ?? "Starting…"}
            </div>
          )}
          <div className="input-row">
            <input
              ref={inputRef}
              value={input}
              onChange={onChange}
              onKeyDown={onKey}
              placeholder="Message…  (↵)"
              disabled={failed}
              autoFocus
            />
            {sending ? (
              <button
                className="send stop"
                onClick={() => void stop()}
                aria-label="Stop"
                title="Stop (Esc)"
              >
                ⏹
              </button>
            ) : (
              <button
                className="send"
                onClick={onSend}
                disabled={!ready || !input.trim()}
                aria-label="Send"
              >
                ➤
              </button>
            )}
          </div>
        </>
      )}
    </>
  );
}

export default ChatPanel;
