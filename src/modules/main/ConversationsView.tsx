import "./ConversationsView.css";
import { useCallback, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { COMMANDS, toError } from "../ipc";
import { formatAge } from "./BriefingView";
import { useRefreshOnFocus } from "./useRefreshOnFocus";

export type ConversationParticipant = {
  address: string;
  display: string;
};

export type ConversationRow = {
  conversation_id: string;
  subject: string;
  participants: ConversationParticipant[];
  participant_count: number;
  message_count: number;
  last_date_unix_ms: number;
  last_direction: "in" | "out";
};

export type ConversationsDoc = {
  conversations: ConversationRow[];
};

const RENDERED_PARTICIPANTS = 4;

function participantsLine(row: ConversationRow): string {
  const names = row.participants
    .slice(0, RENDERED_PARTICIPANTS)
    .map((p) => p.display || p.address);
  const extra = row.participant_count - names.length;
  if (extra > 0) names.push(`+${extra}`);
  return names.join(", ");
}

function rowLine(row: ConversationRow): string {
  return [row.subject, participantsLine(row), String(row.message_count)]
    .filter(Boolean)
    .join(" · ");
}

function ConversationsView() {
  const [doc, setDoc] = useState<ConversationsDoc | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const inFlight = useRef(false);

  const load = useCallback(() => {
    if (inFlight.current) return;
    inFlight.current = true;
    invoke<ConversationsDoc>(COMMANDS.conversations)
      .then((d) => {
        setDoc(d);
        setError(null);
      })
      .catch((e) => setError(toError(e)))
      .finally(() => {
        inFlight.current = false;
        setLoading(false);
      });
  }, []);

  useRefreshOnFocus(load);

  const nowMs = Date.now();

  return (
    <div className="view conversations-view">
      {error && <div className="conversations-status err">{error}</div>}
      {!error && loading && doc === null && (
        <div className="conversations-status">Loading…</div>
      )}
      {!error && doc !== null && doc.conversations.length === 0 && (
        <div className="conversations-status">No active conversations.</div>
      )}
      {!error && doc !== null && doc.conversations.length > 0 && (
        <ul className="conversations-rows">
          {doc.conversations.map((row) => (
            <li key={row.conversation_id} className="conversations-row">
              <span className="conversations-row-main">{rowLine(row)}</span>
              <span className="conversations-age">
                {formatAge(row.last_date_unix_ms, nowMs)}
              </span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export default ConversationsView;
