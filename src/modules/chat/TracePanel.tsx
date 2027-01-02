import "./TracePanel.css";
import { ChevronRightIcon, XIcon } from "lucide-react";
import { Fragment, useEffect, useState } from "react";
import { useStore } from "@nanostores/react";
import { fetchAskTrace, type AskTraceRead, type RerankCandidate } from "./trace";
import { $answeredRequestId } from "./store";
import { $shownTraceRequestId, closeTrace } from "./tracePanelStore";

type TraceState =
  | { kind: "loading" | "not_found" }
  | { kind: "error"; message: string }
  | { kind: "ready"; trace: AskTraceRead };

type DefinitionRow = readonly [string, string | number | boolean | null];
const formatTime = (unixMilliseconds: number) =>
  new Date(unixMilliseconds).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
const formatDate = (unixSeconds: number) => new Date(unixSeconds * 1000).toLocaleDateString();
const plainCode = (code: string | null) => (code === null ? null : code.replace(/_/g, " "));
function formatValue(value: string | number | boolean | null): string {
  if (value === null) return "—";
  if (typeof value === "boolean") return value ? "yes" : "no";
  return String(value);
}
const LANE_NAMES: Record<RerankCandidate["lane"], string> = { fts: "keyword", knn: "semantic", both: "both" };

function DefinitionList({ rows }: { readonly rows: readonly DefinitionRow[] }) {
  return (
    <dl className="trace-panel-definitions">
      {rows.map(([label, value]) => <div className="trace-panel-definition" key={label}><dt className="trace-panel-definition-label">{label}</dt><dd className="trace-panel-definition-value">{formatValue(value)}</dd></div>)}
    </dl>
  );
}

function TraceBody({ trace }: { readonly trace: AskTraceRead }) {
  const { router, candidates, emptyLanes, facts } = trace;
  const { fts, knn } = candidates.retriever;
  const reranker = candidates.reranker;
  const shownAboveCut = reranker.filter((candidate) => candidate.above_cut).length;
  const firstBelowCut = reranker.findIndex((candidate) => !candidate.above_cut);
  const rejected = facts.newer_rejected_fact;
  const rejectedDate = rejected?.value_date ? ` (${rejected.value_date})` : "";
  const rejectedStatus = rejected?.status ? ` - ${plainCode(rejected.status) ?? ""}` : "";
  return (
    <div className="trace-panel-folds">
      <details className="trace-panel-fold">
        <summary className="trace-panel-summary"><ChevronRightIcon aria-hidden="true" />How the question was read</summary>
        <div className="trace-panel-body">
          <DefinitionList rows={[
            ["Read as", plainCode(router.action)], ["From", router.sender], ["To", router.to],
            ["Mailbox", router.mailbox], ["Order", router.order], ["Look back", router.since_days === null ? null : `${String(router.since_days)} days`],
            ["Unread only", router.unread_only], ["Conversation thread", router.conversation],
          ]} />
          {router.terms.length > 0 && (
            <div className="trace-panel-chips">
              {router.terms.map((term) => <span className="trace-panel-chip" key={term}>{term}</span>)}
            </div>
          )}
          <div className="trace-panel-status">
            <span>{plainCode(router.provenance)}</span>
            {router.backstop && <span className="trace-panel-chip">fallback</span>}
            {router.degraded && <span className="trace-panel-chip">partial</span>}
          </div>
        </div>
      </details>
      <details className="trace-panel-fold" open>
        <summary className="trace-panel-summary"><ChevronRightIcon aria-hidden="true" />What was found</summary>
        <div className="trace-panel-body">
          {emptyLanes.conversation_thread && <div className="trace-panel-micro">Conversation thread</div>}
          {(fts.length > 0 || emptyLanes.fts_empty) && (
            <div className="trace-panel-block">
              <div className="trace-panel-micro">Keyword matches</div>
              {fts.length === 0 ? <div className="trace-panel-muted">No keyword matches</div> : fts.map((candidate) => <div className="trace-panel-lane-row" key={`fts-${candidate.message_id}`}><span className="trace-panel-chip">rank {String(candidate.rank)}</span><span className="trace-panel-snippet">{candidate.snippet}</span></div>)}
            </div>
          )}
          {(knn.length > 0 || emptyLanes.knn_empty || emptyLanes.vector_degraded) && (
            <div className="trace-panel-block">
              <div className="trace-panel-micro">Semantic matches</div>
              {knn.length === 0 ? <div className="trace-panel-muted">{emptyLanes.vector_degraded ? "Semantic search was partial" : "No semantic matches"}</div> : knn.map((candidate) => <div className="trace-panel-lane-row" key={`knn-${candidate.message_id}-${String(candidate.chunk_index)}`}><span className="trace-panel-chip">rank {String(candidate.rank)}</span><span className="trace-panel-stat">distance {candidate.distance.toFixed(2)} · part {String(candidate.chunk_index + 1)}</span></div>)}
            </div>
          )}
          {reranker.length > 0 && (
            <div className="trace-panel-block">
              <div className="trace-panel-micro">Combined ranking</div>
              {reranker.map((candidate, index) => (
                <Fragment key={`reranker-${candidate.message_id}-${String(index)}`}>
                  {firstBelowCut > 0 && index === firstBelowCut && <div className="trace-panel-cut"><span className="trace-panel-cut-caption">cut: {shownAboveCut} shown of {reranker.length} ranked</span></div>}
                  <div className={`trace-panel-rank-row${candidate.above_cut ? "" : " trace-panel-below-cut"}`}><span className="trace-panel-col-lane">{LANE_NAMES[candidate.lane]}</span><span className="trace-panel-col-rank">keyword {formatValue(candidate.fts_rank)}</span><span className="trace-panel-col-rank">semantic {formatValue(candidate.knn_rank)}</span><span className="trace-panel-col-score">score {candidate.score.toFixed(4)}</span></div>
                </Fragment>
              ))}
            </div>
          )}
        </div>
      </details>
      <details className="trace-panel-fold" open>
        <summary className="trace-panel-summary"><ChevronRightIcon aria-hidden="true" />What the facts said</summary>
        <div className="trace-panel-body">
          {facts.considered.length === 0 ? <div className="trace-panel-muted">No facts consulted.</div> : facts.considered.map((fact, index) => {
            const sourceDate = fact.source_date_unix_s != null ? formatDate(fact.source_date_unix_s) : null;
            return (
              <div className="trace-panel-fact" key={`${fact.kind}-${String(index)}`}>
                <div className="trace-panel-fact-head"><span className="trace-panel-chip">{plainCode(fact.kind)}</span><span className="trace-panel-fact-value">{fact.value}</span>{fact.won && <span className="trace-panel-won">won</span>}</div>
                {fact.source_subject && <div className="trace-panel-provenance">from &quot;{fact.source_subject}&quot;{sourceDate ? ` (${sourceDate})` : ""}</div>}
              </div>
            );
          })}
          {rejected && <div className="trace-panel-rejected">Newer fact, not used: {rejected.value}{rejectedDate}{rejectedStatus}</div>}
        </div>
      </details>
      {trace.droppedRows > 0 && <details className="trace-panel-fold"><summary className="trace-panel-summary"><ChevronRightIcon aria-hidden="true" />What was dropped</summary><div className="trace-panel-body"><div className="trace-panel-muted">{String(trace.droppedRows)} invalid entries discarded.</div></div></details>}
      <details className="trace-panel-fold"><summary className="trace-panel-summary"><ChevronRightIcon aria-hidden="true" />The answer</summary><div className="trace-panel-body"><DefinitionList rows={[["Used", plainCode(trace.tool)], ["Outcome", plainCode(trace.outcome)], ["Language", plainCode(trace.lang)]]} /></div></details>
    </div>
  );
}

function TraceContent({ requestId }: { readonly requestId: number }) {
  const answeredRequestId = useStore($answeredRequestId);
  const [state, setState] = useState<TraceState>({ kind: "loading" });
  useEffect(() => {
    let cancelled = false;
    void fetchAskTrace(requestId).then(
      (trace) => { if (!cancelled) setState(trace === null ? { kind: "not_found" } : { kind: "ready", trace }); },
      (error: unknown) => { if (!cancelled) setState({ kind: "error", message: error instanceof Error ? error.message : String(error) }); },
    );
    return () => { cancelled = true; };
  }, [requestId]);
  const isOlderAsk = state.kind === "ready" && state.trace.requestId !== answeredRequestId;
  const metaLine = state.kind === "ready"
    ? [plainCode(state.trace.tool), plainCode(state.trace.outcome), formatTime(state.trace.createdAtUnixMs)].filter(Boolean).join(" · ")
    : "";
  return (
    <>
      <header className="trace-panel-header">
        <div className="trace-panel-heading">
          <div className="trace-panel-question">{state.kind === "ready" ? state.trace.question : "Trace"}</div>
          {state.kind === "ready" && (
            <>
              <div className="trace-panel-meta">{metaLine}</div>
              {isOlderAsk && <div className="trace-panel-older">Older question</div>}
            </>
          )}
        </div>
        <button type="button" className="trace-panel-close" onClick={closeTrace} aria-label="Close the trace panel"><XIcon aria-hidden="true" /></button>
      </header>
      <div className="trace-panel-scroll">
        {state.kind === "loading" && <div className="trace-panel-state">Reading the trace...</div>}
        {state.kind === "not_found" && <div className="trace-panel-state">No trace was recorded for this question.</div>}
        {state.kind === "error" && <div className="trace-panel-state">{state.message}</div>}
        {state.kind === "ready" && <TraceBody trace={state.trace} />}
      </div>
    </>
  );
}

function TracePanel() {
  const shownRequestId = useStore($shownTraceRequestId);
  return shownRequestId === null ? null : <aside className="trace-panel" aria-label="Trace"><TraceContent key={shownRequestId} requestId={shownRequestId} /></aside>;
}

export default TracePanel;
