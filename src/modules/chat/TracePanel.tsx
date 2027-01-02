import "./TracePanel.css";
import { XIcon } from "lucide-react";
import { Fragment, useEffect, useState } from "react";
import { useStore } from "@nanostores/react";
import { fetchAskTrace, type AskTraceRead, type RerankCandidate } from "./trace";
import { $answeredRequestId } from "./store";
import { $shownTraceRequestId, closeTrace } from "./tracePanelStore";

type TraceState =
  | { kind: "loading" | "not_found" }
  | { kind: "error"; message: string }
  | { kind: "ready"; trace: AskTraceRead };

type DefRow = readonly [string, string | number | boolean | null];
const formatTime = (ms: number) =>
  new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
const formatDate = (s: number) => new Date(s * 1000).toLocaleDateString();
function formatVal(v: string | number | boolean | null): string {
  if (v === null) return "—";
  if (typeof v === "boolean") return v ? "yes" : "no";
  return String(v);
}
const LANE_NAMES: Record<RerankCandidate["lane"], string> = { fts: "keyword", knn: "vector", both: "both" };

function DefList({ rows }: { readonly rows: readonly DefRow[] }) {
  return (
    <dl className="trace-panel-defs">
      {rows.map(([label, val]) => <div className="trace-panel-def" key={label}><dt className="trace-panel-def-label">{label}</dt><dd className="trace-panel-def-val">{formatVal(val)}</dd></div>)}
    </dl>
  );
}

function TraceBody({ trace }: { readonly trace: AskTraceRead }) {
  const { router, candidates, emptyLanes, facts } = trace;
  const { fts, knn } = candidates.retriever;
  const reranker = candidates.reranker;
  const firstBelow = reranker.findIndex((r) => !r.above_cut);
  const rejected = facts.newer_rejected_fact;
  return (
    <div className="trace-panel-folds">
      <details className="trace-panel-fold">
        <summary className="trace-panel-summary">How the question was read</summary>
        <div className="trace-panel-body">
          <DefList rows={[
            ["action", router.action], ["sender", router.sender], ["to", router.to],
            ["mailbox", router.mailbox], ["order", router.order], ["since_days", router.since_days],
            ["unread_only", router.unread_only], ["conversation", router.conversation],
          ]} />
          {router.terms.length > 0 && (
            <div className="trace-panel-chips">
              {router.terms.map((t) => <span className="trace-panel-chip" key={t}>{t}</span>)}
            </div>
          )}
          <div className="trace-panel-status">
            <span className="dot" data-state={router.degraded ? "failed" : "ready"} />
            <span>{router.provenance}</span>
            {router.backstop && <span className="trace-panel-chip">backstop</span>}
            {router.degraded && <span className="trace-panel-chip">degraded</span>}
          </div>
        </div>
      </details>
      <details className="trace-panel-fold" open>
        <summary className="trace-panel-summary">What was found</summary>
        <div className="trace-panel-body">
          {emptyLanes.conversation_thread && <div className="trace-panel-micro">Conversation thread</div>}
          {(fts.length > 0 || emptyLanes.fts_empty) && (
            <div className="trace-panel-block">
              <div className="trace-panel-micro">Keyword lane</div>
              {fts.length === 0 ? <div className="trace-panel-muted">No keyword hits</div> : fts.map((r) => <div className="trace-panel-lane-row" key={`fts-${r.message_id}`}><span className="trace-panel-chip">rank {String(r.rank)}</span><span className="trace-panel-snippet">{r.snippet}</span></div>)}
            </div>
          )}
          {(knn.length > 0 || emptyLanes.knn_empty || emptyLanes.vector_degraded) && (
            <div className="trace-panel-block">
              <div className="trace-panel-micro">Vector lane</div>
              {knn.length === 0 ? <div className="trace-panel-muted">{emptyLanes.vector_degraded ? "Vector lane degraded" : "No vector hits"}</div> : knn.map((r) => <div className="trace-panel-lane-row" key={`knn-${r.message_id}-${String(r.chunk_index)}`}><span className="trace-panel-chip">rank {String(r.rank)}</span><span className="trace-panel-stat">distance {r.distance.toFixed(2)} · chunk {String(r.chunk_index)}</span></div>)}
            </div>
          )}
          {reranker.length > 0 && (
            <div className="trace-panel-block">
              <div className="trace-panel-micro">Fused ranking</div>
              {reranker.map((r, i) => (
                <Fragment key={`rr-${r.message_id}-${String(i)}`}>
                  {firstBelow > 0 && i === firstBelow && <div className="trace-panel-cut"><span className="trace-panel-cut-caption">cut - {String(firstBelow)} shown of {String(reranker.length)} ranked</span></div>}
                  <div className={`trace-panel-rank-row${r.above_cut ? "" : " trace-panel-below-cut"}`}><span className="trace-panel-col-lane">{LANE_NAMES[r.lane]}</span><span className="trace-panel-col-rank">kw {formatVal(r.fts_rank)}</span><span className="trace-panel-col-rank">vec {formatVal(r.knn_rank)}</span><span className="trace-panel-col-score">score {r.score.toFixed(4)}</span></div>
                </Fragment>
              ))}
            </div>
          )}
        </div>
      </details>
      <details className="trace-panel-fold" open>
        <summary className="trace-panel-summary">What the facts said</summary>
        <div className="trace-panel-body">
          {facts.considered.length === 0 ? <div className="trace-panel-muted">No facts consulted.</div> : facts.considered.map((f, i) => (
            <div className="trace-panel-fact" key={`${f.kind}-${String(i)}`}>
              <div className="trace-panel-fact-head"><span className="trace-panel-chip">{f.kind}</span><span className="trace-panel-fact-val">{f.value}</span>{f.won && <span className="trace-panel-won">won</span>}</div>
              {f.source_subject && <div className="trace-panel-provenance">from &quot;{f.source_subject}&quot;{f.source_date_unix_s != null ? ` (${formatDate(f.source_date_unix_s)})` : ""}</div>}
            </div>
          ))}
          {rejected && <div className="trace-panel-rejected">Rejected newer fact: {rejected.value}{rejected.value_date ? ` (${rejected.value_date})` : ""}{rejected.status ? ` · ${rejected.status}` : ""}</div>}
        </div>
      </details>
      {trace.droppedRows > 0 && <details className="trace-panel-fold"><summary className="trace-panel-summary">What was dropped</summary><div className="trace-panel-body"><div className="trace-panel-muted">{String(trace.droppedRows)} invalid entries discarded.</div></div></details>}
      <details className="trace-panel-fold"><summary className="trace-panel-summary">The answer</summary><div className="trace-panel-body"><DefList rows={[["tool", trace.tool], ["outcome", trace.outcome], ["lang", trace.lang]]} /></div></details>
    </div>
  );
}

function TraceContent({ requestId }: { readonly requestId: number }) {
  const answeredId = useStore($answeredRequestId);
  const [state, setState] = useState<TraceState>({ kind: "loading" });
  useEffect(() => {
    let cancelled = false;
    void fetchAskTrace(requestId).then(
      (trace) => { if (!cancelled) setState(trace === null ? { kind: "not_found" } : { kind: "ready", trace }); },
      (err: unknown) => { if (!cancelled) setState({ kind: "error", message: err instanceof Error ? err.message : String(err) }); },
    );
    return () => { cancelled = true; };
  }, [requestId]);
  const isOlderAsk = state.kind === "ready" && state.trace.requestId !== answeredId;
  return (
    <>
      <header className="trace-panel-header">
        <div className="trace-panel-heading">
          <div className="trace-panel-question">{state.kind === "ready" ? state.trace.question : "Trace"}</div>
          {state.kind === "ready" && (
            <>
              <div className="trace-panel-meta">{[state.trace.tool, state.trace.outcome, formatTime(state.trace.createdAtUnixMs)].filter(Boolean).join(" · ")}</div>
              {isOlderAsk && <div className="trace-panel-older">Older ask</div>}
            </>
          )}
        </div>
        <button type="button" className="trace-panel-close" onClick={closeTrace} aria-label="Close the trace panel"><XIcon aria-hidden="true" /></button>
      </header>
      <div className="trace-panel-scroll">
        {state.kind === "loading" && <div className="trace-panel-state">Reading the trace...</div>}
        {state.kind === "not_found" && <div className="trace-panel-state">No trace was recorded for this ask.</div>}
        {state.kind === "error" && <div className="trace-panel-state">{state.message}</div>}
        {state.kind === "ready" && <TraceBody trace={state.trace} />}
      </div>
    </>
  );
}

function TracePanel() {
  const shownId = useStore($shownTraceRequestId);
  return <aside className="trace-panel" aria-label="Trace">{shownId !== null && <TraceContent key={shownId} requestId={shownId} />}</aside>;
}

export default TracePanel;
