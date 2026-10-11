import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, it } from "vitest";
import type { RunCard } from "../engine/types";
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
    ingestCards([card({ dead: true })]);
    expect(displayCard($liveRun.get())).toBeNull();
    expect(deadCard($liveRun.get())?.run_id).toBe("own-1");
  });
});

describe("refreshLiveCards", () => {
  it("loads the backend's card list and clears a matching pending start", async () => {
    mockIPC((cmd): unknown => {
      if (cmd === "live_run_cards") return [card()];
      throw new Error(`unexpected command: ${cmd}`);
    });
    $liveRun.set({ cards: [], pendingStart: "north", ownedEnded: null });

    await refreshLiveCards();
    const state = $liveRun.get();
    expect(state.cards).toHaveLength(1);
    expect(state.pendingStart).toBeNull();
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
    });
    expect(engineCmds).toBeGreaterThan(0);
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
  });
});
