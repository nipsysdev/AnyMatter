import { afterEach, describe, expect, it } from "vitest";
import { clearMocks } from "@tauri-apps/api/mocks";
import { mockCommands } from "../../testing/mock-commands";
import { COMMANDS } from "../ipc";
import { fetchAskTrace, fetchRecentAskTraces, type AskTrace } from "./trace";

afterEach(() => {
  clearMocks();
});

describe("fetchAskTrace", () => {
  it("invokes ask_trace with the requestId payload", async () => {
    const captured: { cmd?: string; payload?: unknown } = {};
    mockCommands((cmd, payload) => {
      captured.cmd = cmd;
      captured.payload = payload;
      return Promise.resolve(null);
    });

    await fetchAskTrace(7);

    expect(captured.cmd).toBe(COMMANDS.askTrace);
    expect(captured.cmd).toBe("ask_trace");
    expect(captured.payload).toEqual({ requestId: 7 });
  });

  it("passes a resolved trace through unchanged", async () => {
    const trace = { requestId: 7 } as AskTrace;
    mockCommands(() => Promise.resolve(trace));

    expect(await fetchAskTrace(7)).toBe(trace);
  });

  it("surfaces a rejection as the mapped error", async () => {
    mockCommands(() => Promise.reject(new Error("store inactive")));

    await expect(fetchAskTrace(7)).rejects.toThrow("store inactive");
  });
});

describe("fetchRecentAskTraces", () => {
  it("invokes recent_ask_traces with no payload", async () => {
    const captured: { cmd?: string; payload?: unknown } = {};
    mockCommands((cmd, payload) => {
      captured.cmd = cmd;
      captured.payload = payload;
      return Promise.resolve([]);
    });

    await fetchRecentAskTraces();

    expect(captured.cmd).toBe(COMMANDS.recentAskTraces);
    expect(captured.cmd).toBe("recent_ask_traces");
    expect(captured.payload).toEqual({});
  });

  it("passes the resolved summaries through", async () => {
    const summaries = [
      { requestId: 3, createdAtUnixMs: 20, question: "q", lang: null, tool: null, outcome: null },
    ];
    mockCommands(() => Promise.resolve(summaries));

    expect(await fetchRecentAskTraces()).toBe(summaries);
  });

  it("surfaces a rejection as the mapped error", async () => {
    mockCommands(() => Promise.reject(new Error("store inactive")));

    await expect(fetchRecentAskTraces()).rejects.toThrow("store inactive");
  });
});
