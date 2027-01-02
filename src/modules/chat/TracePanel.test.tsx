import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import { COMMANDS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";
import { queryAllByClassName } from "../../testing/dom-queries";
import type { AskTraceRead } from "./trace";
import TracePanel from "./TracePanel";
import { $answeredRequestId } from "./store";
import { $shownTraceRequestId, $tracePanelOpen, openTrace } from "./tracePanelStore";

const makeTrace = (overrides?: Partial<AskTraceRead>): AskTraceRead => ({
  requestId: 42, createdAtUnixMs: 1_789_214_400_000,
  question: "What did Sarah send about the loft?",
  lang: "en", tool: "search_mail", outcome: "answered", droppedRows: 2,
  router: { action: "search", sender: "Sarah", to: null, mailbox: "inbox", order: "newest", since_days: 30, terms: ["loft", "plans"], unread_only: false, conversation: false, provenance: "router", backstop: false, degraded: false, hit_count: 3 },
  candidates: {
    retriever: {
      fts: [{ message_id: "m1", rank: 1, snippet: "Loft plans attached" }, { message_id: "m2", rank: 2, snippet: "Updated loft timeline" }, { message_id: "m3", rank: 3, snippet: "Loft inspection notes" }],
      knn: [{ message_id: "m1", chunk_index: 0, rank: 1, distance: 0.42 }, { message_id: "m4", chunk_index: 1, rank: 2, distance: 0.51 }, { message_id: "m5", chunk_index: 0, rank: 3, distance: 0.63 }],
    },
    reranker: [
      { message_id: "m1", lane: "both", fts_rank: 1, knn_rank: 1, score: 0.0312, above_cut: true },
      { message_id: "m2", lane: "fts", fts_rank: 2, knn_rank: null, score: 0.0298, above_cut: true },
      { message_id: "m4", lane: "knn", fts_rank: null, knn_rank: 2, score: 0.0271, above_cut: true },
      { message_id: "m3", lane: "fts", fts_rank: 3, knn_rank: null, score: 0.0154, above_cut: false },
      { message_id: "m5", lane: "knn", fts_rank: null, knn_rank: 3, score: 0.012, above_cut: false },
      { message_id: "m6", lane: "both", fts_rank: 4, knn_rank: 4, score: 0.0091, above_cut: false },
    ],
  },
  emptyLanes: { fts_empty: false, knn_empty: false, vector_degraded: false, conversation_thread: false },
  facts: { considered: [], newer_rejected_fact: null },
  ...overrides,
});

beforeEach(() => { $answeredRequestId.set(null); $shownTraceRequestId.set(null); $tracePanelOpen.set(false); });
afterEach(() => { clearMocks(); });

describe("TracePanel", () => {
  it("renders header question, meta, and the five folds with the default open and closed folds", async () => {
    mockCommands((command) => (command === COMMANDS.askTrace ? Promise.resolve(makeTrace()) : null));
    $answeredRequestId.set(42); openTrace(42); render(<TracePanel />);
    expect(await screen.findByText("What did Sarah send about the loft?")).toBeDefined();
    expect(screen.getByText(/search mail · answered · \d{2}:\d{2}/)).toBeDefined();
    const folds = screen.getAllByRole("group");
    expect(folds).toHaveLength(5);
    expect(folds.map((fold) => (fold as HTMLDetailsElement).open)).toEqual([false, true, true, false, false]);
  });

  it("places the cut line between the last above-cut row and first below-cut row with both counts", async () => {
    mockCommands((command) => (command === COMMANDS.askTrace ? Promise.resolve(makeTrace()) : null));
    $answeredRequestId.set(42); openTrace(42); render(<TracePanel />);
    const cutCaption = await screen.findByText("cut: 3 shown of 6 ranked");
    const rankRows = queryAllByClassName("trace-panel-rank-row");
    const rowTexts = rankRows.map((row) => row.textContent);
    const lastAboveCutIndex = rowTexts.findIndex((rowText) => rowText.includes("score 0.0271"));
    const firstBelowCutIndex = rowTexts.findIndex((rowText) => rowText.includes("score 0.0154"));
    expect(lastAboveCutIndex).toBe(2);
    expect(firstBelowCutIndex).toBe(3);
    const lastAboveCutRow = rankRows[lastAboveCutIndex];
    const firstBelowCutRow = rankRows[firstBelowCutIndex];
    if (!lastAboveCutRow || !firstBelowCutRow) throw new Error("expected rank rows");
    expect(cutCaption.compareDocumentPosition(lastAboveCutRow) & Node.DOCUMENT_POSITION_PRECEDING).toBeTruthy();
    expect(cutCaption.compareDocumentPosition(firstBelowCutRow) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("renders the rejected newer fact line dimmed when present and omits it when null", async () => {
    let currentTrace: AskTraceRead | null = makeTrace({
      facts: {
        considered: [{ kind: "deadline", value: "Nov 15", value_date: "2026-11-15", source_subject: "Delivery plan", source_date_unix_s: 1_789_214_400, won: true }],
        newer_rejected_fact: { value: "Nov 22", value_date: "2026-11-22", valid_from_unix_ms: null, status: "superseded", source: "mail" },
      },
    });
    mockCommands((command) => (command === COMMANDS.askTrace ? Promise.resolve(currentTrace) : null));
    $answeredRequestId.set(42); openTrace(42); render(<TracePanel />);
    const rejectedLine = await screen.findByText(/Newer fact, not used: Nov 22 \(2026-11-22\) - superseded/);
    expect(rejectedLine.classList.contains("trace-panel-rejected")).toBe(true);
    currentTrace = makeTrace();
    act(() => { openTrace(43); });
    expect(await screen.findByText("No facts consulted.")).toBeDefined();
    expect(screen.queryByText(/Newer fact, not used:/)).toBeNull();
  });

  it("omits the dropped fold when droppedRows is 0", async () => {
    mockCommands((command) => (command === COMMANDS.askTrace ? Promise.resolve(makeTrace({ droppedRows: 0 })) : null));
    $answeredRequestId.set(42); openTrace(42); render(<TracePanel />);
    await screen.findByText("What did Sarah send about the loft?");
    expect(screen.queryByText("What was dropped")).toBeNull();
    expect(screen.getAllByRole("group")).toHaveLength(4);
  });

  it("shows the older question marker only when the shown id differs from $answeredRequestId", async () => {
    mockCommands((command, payload) => (command === COMMANDS.askTrace ? Promise.resolve(makeTrace({ requestId: (payload as { requestId: number }).requestId })) : null));
    $answeredRequestId.set(42); openTrace(42); render(<TracePanel />);
    await screen.findByText("What did Sarah send about the loft?");
    expect(screen.queryByText("Older question")).toBeNull();
    act(() => { openTrace(41); });
    expect(await screen.findByText("Older question")).toBeDefined();
  });

  it("closes the panel when the close button is clicked", async () => {
    mockCommands((command) => (command === COMMANDS.askTrace ? Promise.resolve(makeTrace()) : null));
    $answeredRequestId.set(42); openTrace(42); render(<TracePanel />);
    await screen.findByText("What did Sarah send about the loft?");
    fireEvent.click(screen.getByRole("button", { name: "Close the trace panel" }));
    expect(screen.queryByRole("complementary", { name: "Trace" })).toBeNull();
  });

  it("renders the not-found and error states", async () => {
    let fail = false;
    mockCommands((command) => {
      if (command !== COMMANDS.askTrace) return null;
      return fail ? Promise.reject(new Error("trace store unavailable")) : Promise.resolve(null);
    });
    openTrace(42); render(<TracePanel />);
    expect(await screen.findByText("No trace was recorded for this question.")).toBeDefined();
    fail = true;
    act(() => { openTrace(43); });
    expect(await screen.findByText("trace store unavailable")).toBeDefined();
  });

  it("calls fetchAskTrace once per shown request id change", async () => {
    const spy = vi.fn((command: string) => (command === COMMANDS.askTrace ? Promise.resolve(makeTrace()) : null));
    mockCommands(spy);
    $answeredRequestId.set(42); openTrace(42);
    const { rerender } = render(<TracePanel />);
    await screen.findByText("What did Sarah send about the loft?");
    expect(spy).toHaveBeenCalledTimes(1);
    rerender(<TracePanel />);
    expect(spy).toHaveBeenCalledTimes(1);
    act(() => { openTrace(99); });
    await waitFor(() => { expect(spy).toHaveBeenCalledTimes(2); });
  });
});
