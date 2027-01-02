import "./ChatPanel.css";
import { ArrowUpIcon, SquareIcon } from "lucide-react";
import {
  useEffect,
  useRef,
  type ChangeEvent,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import { useStore } from "@nanostores/react";
import { $mlxStatus } from "../mlx/store";
import { $importing } from "../account/store";
import { $jobs } from "../jobs/store";
import { $storeStatus } from "../store/store";
import { isPipelineBusy } from "../pipeline-status";
import {
  $answeredRequestId,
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
import { openTrace } from "./tracePanelStore";
import type { AskErrorCopy } from "./errors";
import type { AnswerForm, AskPhase } from "./store";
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
            onClick={() => {
              setInput(example);
            }}
          >
            {example}
          </button>
        ))}
      </div>
      <span className="privacy-line">{greeting.privacyLine}</span>
    </div>
  );
}

// The response slot's precedence: an error, the typed form, the plain
// reply, then the sending progressions — otherwise the greeting (or
// nothing once the model has failed).
function responseBody(response: {
  error: AskErrorCopy | null;
  form: AnswerForm | null;
  reply: string;
  sending: boolean;
  statusText: string | null;
  phase: AskPhase | null;
  failed: boolean;
}): ReactNode {
  if (response.error) {
    return (
      <div className="err">
        <div>{response.error.sentence}</div>
        {response.error.action && (
          <div className="err-action">{response.error.action}</div>
        )}
      </div>
    );
  }
  if (response.form) {
    return <AnswerFormView form={response.form} doneText={response.reply} />;
  }
  if (response.reply) return <>{response.reply}</>;
  if (response.sending && response.statusText) {
    return <span className="muted">{response.statusText}</span>;
  }
  if (response.sending && response.phase === "searching_mail") {
    return <span className="muted">Looking through what I know…</span>;
  }
  if (response.sending) return <span className="muted">…</span>;
  if (response.failed) return null;
  return <GreetingBlock />;
}

function ChatPanel() {
  const status = useStore($mlxStatus);
  const importing = useStore($importing);
  const jobs = useStore($jobs);
  const storeStatus = useStore($storeStatus);
  const input = useStore($input);
  const reply = useStore($reply);
  const sending = useStore($sending);
  const error = useStore($error);
  const phase = useStore($phase);
  const statusText = useStore($statusText);
  const form = useStore($form);
  const answeredRequestId = useStore($answeredRequestId);
  const inputRef = useRef<HTMLInputElement>(null);

  const ready = !!status?.ready;
  const failed = status?.phase === "failed";
  const waking = !ready && !failed;
  const busy = isPipelineBusy(importing, status, storeStatus, jobs);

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
    void send().finally(() => inputRef.current?.focus());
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
    return () => {
      window.removeEventListener("keydown", onKey);
    };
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
          <div className="progress-text err">{status.detail}</div>
        </div>
      )}

      {(ready || waking || failed) && (
        <>
          <div className="response">
            {responseBody({ error, form, reply, sending, statusText, phase, failed })}
          </div>
          {answeredRequestId !== null && !sending && !error && (form !== null || reply !== "") && (
            <button type="button" className="why-link" onClick={() => { openTrace(answeredRequestId); }}>why?</button>
          )}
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
          {busy && (
            <div className="busy-hint">
              Still reading your mail — answers might miss things
            </div>
          )}
          <div className="input-row">
            <input
              ref={inputRef}
              value={input}
              onChange={onChange}
              onKeyDown={onKey}
              placeholder="Message…  (↵)"
              readOnly={failed}
              autoFocus
            />
            {sending ? (
              <button
                className="send stop"
                onClick={() => void stop()}
                aria-label="Stop"
                title="Stop (Esc)"
              >
                <SquareIcon aria-hidden="true" />
              </button>
            ) : (
              <button
                className="send"
                onClick={onSend}
                disabled={!ready || !input.trim()}
                aria-label="Send"
              >
                <ArrowUpIcon aria-hidden="true" />
              </button>
            )}
          </div>
        </>
      )}
    </>
  );
}

export default ChatPanel;
