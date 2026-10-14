import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, it } from "vitest";
import type { RunCard } from "../engine/types";
import { $runsList } from "./list-store";
import {
  $liveRun,
  deadCard,
  displayCard,
  ingestCards,
  ingestOwnedEnded,
  refreshLiveCards,
  resetLiveRun,
  startRun,
} from "./live";

function card(overrides: Partial<RunCard> = {}): RunCard {
  return {
    schema: "anymatter.eval.runcard",
    run_id: "own-1",
    scenario: "north",
    owner: "gui",
    started_at_unix_ms: 1_000,
    alive_at_unix_ms: 900_000,
    repeats: 3,
    repeat: 1,
    phase: "generate",
    done: 40,
    total: 151,
    rate_per_sec: 4.5,
    eta_ms: 125_000,
    elapsed_ms: 900_000,
    events: ["generate 40/151"],
    last_email: null,
    email_facts: [],
    facts_total: 0,
    filings_total: 0,
    last_matter: null,
    matter_emails: [],
    ask: null,
    dead: false,
    ...overrides,
  };
}

const foreign = (overrides: Partial<RunCard> = {}) =>
  card({ run_id: "ext-1", owner: "terminal", ...overrides });

afterEach(() => {
  resetLiveRun();
});

describe("displayCard", () => {
  it("prefers the owned run and labels the rest as foreign", () => {
    expect(displayCard($liveRun.get())).toBeNull();

    ingestCards([foreign()]);
    expect(displayCard($liveRun.get())).toMatchObject({
      kind: "foreign",
      card: { run_id: "ext-1" },
    });

    ingestCards([foreign(), card()]);
    expect(displayCard($liveRun.get())).toMatchObject({
      kind: "owned",
      card: { run_id: "own-1" },
    });
  });

  it("never shows a dead card as the live run", () => {
    ingestCards([card()]);
    ingestCards([card({ dead: true })]);
    expect(displayCard($liveRun.get())).toBeNull();
    // The watcher saw this card alive before its heartbeat loss, so
    // it stands as the abrupt end.
    expect(deadCard($liveRun.get())?.run_id).toBe("own-1");
  });

  it("never surfaces a dead card the watcher never saw alive", () => {
    ingestCards([card({ dead: true, run_id: "ghost-1" })]);
    expect(displayCard($liveRun.get())).toBeNull();
    expect(deadCard($liveRun.get())).toBeNull();
  });
});

describe("refreshLiveCards", () => {
  it("loads the backend's card list and clears a matching pending start", async () => {
    mockIPC((cmd): unknown => {
      if (cmd === "live_run_cards") return [card()];
      throw new Error(`unexpected command: ${cmd}`);
    });
    $liveRun.set({
      cards: [],
      pendingStart: "north",
      ownedEnded: null,
      ownedRunId: null,
      seenAlive: new Set(),
    });

    await refreshLiveCards();
    const state = $liveRun.get();
    expect(state.cards).toHaveLength(1);
    expect(state.pendingStart).toBeNull();
  });

  it("keeps the pending start when only a dead card matches", () => {
    $liveRun.set({
      cards: [],
      pendingStart: "north",
      ownedEnded: null,
      ownedRunId: null,
      seenAlive: new Set(),
    });

    // A dead leftover of an old crashed run must not read as the new
    // spawn's arrival.
    ingestCards([card({ dead: true })]);
    expect($liveRun.get().pendingStart).toBe("north");

    ingestCards([card()]);
    expect($liveRun.get().pendingStart).toBeNull();
  });

  it("remembers the owned card's run id for the ended summary", async () => {
    mockIPC((cmd): unknown => {
      if (cmd === "live_run_cards") return [card()];
      throw new Error(`unexpected command: ${cmd}`);
    });

    await refreshLiveCards();
    // The engine deletes the card on a clean finish, so the id must
    // outlive the card it came from.
    ingestCards([]);
    expect($liveRun.get().ownedRunId).toBe("own-1");

    ingestOwnedEnded({ exit: 0, stopped_by_user: false, stderr_tail: "" });
    expect($liveRun.get().ownedEnded?.runId).toBe("own-1");
  });

  it("never lets a foreign card name the owned record", async () => {
    mockIPC((cmd): unknown => {
      if (cmd === "live_run_cards") return [foreign()];
      throw new Error(`unexpected command: ${cmd}`);
    });

    await refreshLiveCards();
    ingestOwnedEnded({ exit: 0, stopped_by_user: false, stderr_tail: "" });
    expect($liveRun.get().ownedEnded?.runId).toBeNull();
  });

  it("triggers the history refresh when a foreign run finishes cleanly", async () => {
    let engineCmds = 0;
    let cards: RunCard[] = [foreign()];
    mockIPC((cmd): unknown => {
      if (cmd === "live_run_cards") return cards;
      if (cmd === "engine_cmd") {
        engineCmds += 1;
        return { exit: 1, stdout: "", stderr: "unused" };
      }
      throw new Error(`unexpected command: ${cmd}`);
    });

    await refreshLiveCards();
    expect(engineCmds).toBe(0);

    cards = [];
    await refreshLiveCards();
    expect(engineCmds).toBeGreaterThan(0);
  });

  it("leaves the history alone when an owned card vanishes", async () => {
    let engineCmds = 0;
    let cards: RunCard[] = [card()];
    mockIPC((cmd): unknown => {
      if (cmd === "live_run_cards") return cards;
      if (cmd === "engine_cmd") {
        engineCmds += 1;
        return { exit: 1, stdout: "", stderr: "unused" };
      }
      throw new Error(`unexpected command: ${cmd}`);
    });

    await refreshLiveCards();
    cards = [];
    await refreshLiveCards();
    // The owned run's end story comes from runs://owned-ended instead.
    expect(engineCmds).toBe(0);
  });
});

describe("ingestOwnedEnded", () => {
  it("records the outcome and triggers the history refresh", () => {
    let engineCmds = 0;
    mockIPC((cmd) => {
      if (cmd === "engine_cmd") {
        engineCmds += 1;
        return { exit: 1, stdout: "", stderr: "unused" };
      }
      throw new Error(`unexpected command: ${cmd}`);
    });

    ingestOwnedEnded({ exit: 1, stopped_by_user: false, stderr_tail: "boom" });
    expect($liveRun.get().ownedEnded).toEqual({
      exit: 1,
      stoppedByUser: false,
      stderrTail: "boom",
      // No owned card was ever seen, so no record to name.
      runId: null,
    });
    expect(engineCmds).toBeGreaterThan(0);
  });

  it("refreshes history in place instead of resetting it", () => {
    mockIPC((cmd) => {
      if (cmd === "engine_cmd") {
        return { exit: 0, stdout: "", stderr: "" };
      }
      throw new Error(`unexpected command: ${cmd}`);
    });

    // The headless proxy for "the whole thing reloads" on stop: the
    // end-of-run refresh must never drop a page's ready data back to
    // its cold-start loading state.
    const runs = { schema_version: 2, runs: [], unreadable: [] };
    $runsList.set({ status: "ready", runs });

    ingestOwnedEnded({ exit: null, stopped_by_user: true, stderr_tail: "" });
    const state = $runsList.get();
    expect(state.status).toBe("ready");
    expect(state.status === "ready" && state.runs).toBe(runs);
  });
});

describe("startRun", () => {
  it("initiates from an empty board and skips while a run is live", async () => {
    mockIPC((cmd) => {
      if (cmd === "run_start") return null;
      throw new Error(`unexpected command: ${cmd}`);
    });
    expect(await startRun("north")).toBe(true);
    expect($liveRun.get().pendingStart).toBe("north");

    // A foreign card blocks a second start just like an owned one.
    ingestCards([foreign()]);
    expect(await startRun("other")).toBe(false);
  });

  it("records a refused start as the owned end", async () => {
    mockIPC(() => {
      throw new Error("a run is already active (scenario north, started by terminal)");
    });
    expect(await startRun("north")).toBe(true);
    const state = $liveRun.get();
    expect(state.pendingStart).toBeNull();
    expect(state.ownedEnded?.stderrTail).toContain("a run is already active");
    expect(state.ownedEnded?.runId).toBeNull();
  });

  it("forgets the previous run's record id when a new run starts", async () => {
    mockIPC((cmd) => {
      if (cmd === "run_start") return null;
      throw new Error(`unexpected command: ${cmd}`);
    });
    ingestCards([card()]);
    ingestCards([]);
    expect($liveRun.get().ownedRunId).toBe("own-1");

    expect(await startRun("north")).toBe(true);
    // The next card belongs to the new run; the old id must never
    // pose as its record.
    expect($liveRun.get().ownedRunId).toBeNull();
  });

  it("never adopts a dead owned card's run id after a start reset", async () => {
    mockIPC((cmd) => {
      if (cmd === "run_start") return null;
      throw new Error(`unexpected command: ${cmd}`);
    });

    ingestCards([card({ dead: true, run_id: "old-1" })]);
    expect(await startRun("north")).toBe(true);
    // The whiteboard keeps republishing the leftover dead card, and
    // the new run's card is never seen: the old run's id must stay
    // forgotten.
    ingestCards([card({ dead: true, run_id: "old-1" })]);
    expect($liveRun.get().ownedRunId).toBeNull();
  });
});

describe("resetLiveRun", () => {
  it("clears the watcher's seen-alive memory", () => {
    ingestCards([card()]);
    resetLiveRun();

    // After the reset the same card arriving dead is a first sight:
    // it was never seen alive, so it never surfaces as an abrupt end.
    ingestCards([card({ dead: true })]);
    expect(deadCard($liveRun.get())).toBeNull();
  });
});
