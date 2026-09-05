import "./BriefingView.css";
import { useCallback, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { COMMANDS, toError } from "../ipc";
import { useRefreshOnFocus } from "./useRefreshOnFocus";

// The briefing wire shapes (snake_case, backend-pinned). Rows are
// pointers — contact/subject/count only, never message bodies.
export type BriefingPersonRow = {
  sender: string;
  display: string;
  subject: string;
  message_count: number;
  message_id: string;
  date_unix_ms: number;
};

export type BriefingAutomatedRow = {
  sender: string;
  display: string;
  message_count: number;
  latest_subject: string;
  latest_date_unix_ms: number;
};

export type BriefingDoc = {
  since_unix_ms: number;
  generated_at_unix_ms: number;
  people: BriefingPersonRow[];
  automated: BriefingAutomatedRow[];
};

export function formatAge(dateUnixMs: number, nowMs: number): string {
  const elapsed = Math.max(0, nowMs - dateUnixMs);
  const minutes = Math.floor(elapsed / 60_000);
  if (minutes < 1) return "just now";
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h`;
  return `${Math.floor(hours / 24)}d`;
}

function personLine(row: BriefingPersonRow): string {
  return [
    row.display || row.sender,
    row.subject,
    row.message_count > 1 ? String(row.message_count) : null,
  ]
    .filter(Boolean)
    .join(" · ");
}

function automatedLine(row: BriefingAutomatedRow): string {
  return [row.display || row.sender, String(row.message_count), row.latest_subject]
    .filter(Boolean)
    .join(" · ");
}

function BriefingView() {
  const [doc, setDoc] = useState<BriefingDoc | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const inFlight = useRef(false);

  const load = useCallback(() => {
    if (inFlight.current) return;
    inFlight.current = true;
    invoke<BriefingDoc>(COMMANDS.briefing)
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
    <div className="view briefing-view">
      {error && <div className="briefing-status err">{error}</div>}
      {!error && loading && doc === null && (
        <div className="briefing-status">Loading…</div>
      )}
      {!error && doc !== null && (
        <>
          <header className="briefing-header">
            <h2>Since you last looked</h2>
            <span className="briefing-since">
              {formatAge(doc.since_unix_ms, nowMs)}
            </span>
          </header>
          {doc.people.length > 0 && (
            <section className="briefing-section">
              <h3>From people</h3>
              <ul className="briefing-rows">
                {doc.people.map((row) => (
                  <li key={row.message_id} className="briefing-row">
                    <span className="briefing-row-main">{personLine(row)}</span>
                    <span className="briefing-age">
                      {formatAge(row.date_unix_ms, nowMs)}
                    </span>
                  </li>
                ))}
              </ul>
            </section>
          )}
          {doc.automated.length > 0 && (
            <section className="briefing-section">
              <h3>Automated</h3>
              <ul className="briefing-rows">
                {doc.automated.map((row) => (
                  <li key={row.sender} className="briefing-row">
                    <span className="briefing-row-main">{automatedLine(row)}</span>
                    <span className="briefing-age">
                      {formatAge(row.latest_date_unix_ms, nowMs)}
                    </span>
                  </li>
                ))}
              </ul>
            </section>
          )}
          {doc.people.length === 0 && doc.automated.length === 0 && (
            <div className="briefing-status">Nothing new since you last looked.</div>
          )}
        </>
      )}
    </div>
  );
}

export default BriefingView;
