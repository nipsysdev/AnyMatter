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

  useEffect(() => {
    if (ready) void loadGreeting();
  }, [ready]);

  // Focus-after-settle is a DOM concern: it stays out of the store.
  function onSend() {
    send().finally(() => inputRef.current?.focus());
  }

  function onKey(e: KeyboardEvent<HTMLInputElement>) {
    // Enter sends; guard against IME composition confirmations.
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
            ) : form ? (
              <AnswerFormView form={form} doneText={reply} />
            ) : reply ? (
              reply
            ) : sending && statusText ? (
              <span className="muted">{statusText}</span>
            ) : sending && phase === "searching_mail" ? (
              <span className="muted">Searching your mail…</span>
            ) : sending ? (
              <span className="muted">…</span>
            ) : (
              <GreetingBlock />
            )}
          </div>
          {reply && !form && sending && (
            <div className="generating">{statusText ?? "Generating…"}</div>
          )}
          <div className="input-row">
            <input
              ref={inputRef}
              value={input}
              onChange={onChange}
              onKeyDown={onKey}
              placeholder="Message…  (↵)"
              autoFocus
            />
            <button
              className="send"
              onClick={onSend}
              disabled={sending || !input.trim()}
              aria-label="Send"
            >
              ➤
            </button>
          </div>
        </>
      )}
    </>
  );
}

export default ChatPanel;
