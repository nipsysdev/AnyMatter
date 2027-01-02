import { invoke } from "@tauri-apps/api/core";
import { COMMANDS, toErrorWithCause } from "../ipc";

export type RouterTrace = {
  action: string;
  sender: string | null;
  to: string | null;
  mailbox: string;
  order: string | null;
  since_days: number | null;
  terms: string[];
  unread_only: boolean;
  conversation: boolean;
  provenance: string;
  backstop: boolean;
  degraded: boolean;
  hit_count: number | null;
  // picked, verified and filtered are absent when None (serde skip_serializing_if).
  picked?: number;
  verified?: number;
  filtered?: number;
};

export type FtsCandidate = {
  message_id: string;
  rank: number;
  snippet: string;
};

export type KnnCandidate = {
  message_id: string;
  chunk_index: number;
  rank: number;
  distance: number;
};

export type RerankCandidate = {
  message_id: string;
  lane: "fts" | "knn" | "both";
  fts_rank: number | null;
  knn_rank: number | null;
  score: number;
  above_cut: boolean;
};

export type AskTraceCandidates = {
  retriever: { fts: FtsCandidate[]; knn: KnnCandidate[] };
  reranker: RerankCandidate[];
};

export type AskTraceEmptyLanes = {
  fts_empty: boolean;
  knn_empty: boolean;
  vector_degraded: boolean;
  conversation_thread: boolean;
};

export type AskTraceFact = {
  kind: string;
  value: string;
  value_date: string | null;
  source_subject: string | null;
  source_date_unix_s: number | null;
  won: boolean;
};

export type RejectedFact = {
  value: string;
  value_date: string | null;
  valid_from_unix_ms: number | null;
  status: string;
  source: string;
};

export type AskTraceFacts = {
  considered: AskTraceFact[];
  newer_rejected_fact: RejectedFact | null;
};

export type AskTraceRead = {
  requestId: number;
  createdAtUnixMs: number;
  question: string;
  lang: string | null;
  tool: string | null;
  outcome: string | null;
  droppedRows: number;
  router: RouterTrace;
  candidates: AskTraceCandidates;
  emptyLanes: AskTraceEmptyLanes;
  facts: AskTraceFacts;
};

export type AskTraceSummary = {
  requestId: number;
  createdAtUnixMs: number;
  question: string;
  lang: string | null;
  tool: string | null;
  outcome: string | null;
};

export async function fetchAskTrace(requestId: number): Promise<AskTraceRead | null> {
  try {
    return await invoke<AskTraceRead | null>(COMMANDS.askTrace, { requestId });
  } catch (error) {
    throw toErrorWithCause(error);
  }
}

export async function fetchRecentAskTraces(): Promise<AskTraceSummary[]> {
  try {
    return await invoke<AskTraceSummary[]>(COMMANDS.recentAskTraces);
  } catch (e) {
    throw toErrorWithCause(e);
  }
}
