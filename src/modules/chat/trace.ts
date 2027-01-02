import { invoke } from "@tauri-apps/api/core";
import { COMMANDS, toError } from "../ipc";

// Typed mirror of the Rust trace-read DTOs (store/trace.rs, camelCase); nested objects keep the
// recorded snake_case keys. picked/verified/filtered use serde skip_serializing_if: absent, not null.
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

export type AskTraceFacts = {
  considered: AskTraceFact[];
  newer_rejected: boolean;
};

export type AskTrace = {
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

export async function fetchAskTrace(requestId: number): Promise<AskTrace | null> {
  try {
    return await invoke<AskTrace | null>(COMMANDS.askTrace, { requestId });
  } catch (e) {
    const error = new Error(toError(e));
    (error as { cause?: unknown }).cause = e;
    throw error;
  }
}

export async function fetchRecentAskTraces(): Promise<AskTraceSummary[]> {
  try {
    return await invoke<AskTraceSummary[]>(COMMANDS.recentAskTraces);
  } catch (e) {
    const error = new Error(toError(e));
    (error as { cause?: unknown }).cause = e;
    throw error;
  }
}
