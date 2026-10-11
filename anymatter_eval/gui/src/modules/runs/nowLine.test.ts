import { describe, expect, it } from "vitest";
import type { RunCard } from "../engine/types";
import { nowLine, stepLine } from "./nowLine";

function card(overrides: Partial<RunCard> = {}): RunCard {
  return {
    schema: "anymatter.eval.runcard",
    run_id: "own-1",
    scenario: "north",
    owner: "gui",
    started_at_unix_ms: 1_000,
    alive_at_unix_ms: 900_000,
    repeats: 1,
    repeat: 1,
    phase: "extracting",
    done: 97,
    total: 159,
    rate_per_sec: 0,
    eta_ms: null,
    elapsed_ms: 60_000,
    events: [],
    current_email: null,
    current_matter: null,
    facts_tail: [],
    matters_tail: [],
    ask: null,
    dead: false,
    ...overrides,
  };
}

describe("stepLine", () => {
  it("reads phase, current item counts, then the bare percent", () => {
    expect(stepLine(card())).toBe("extracting · email 98 of 159 · 61%");
    expect(
      stepLine(card({ phase: "filing", done: 2, total: 5 })),
    ).toBe("filing · matter 3 of 5 · 40%");
    expect(
      stepLine(card({ phase: "embedding", done: 9, total: 10 })),
    ).toBe("embedding · message 10 of 10 · 90%");
  });

  it("appends the live rate and eta when the card carries them", () => {
    expect(stepLine(card({ rate_per_sec: 2.3, eta_ms: 240_000 }))).toBe(
      "extracting · email 98 of 159 · 61% · 2.3 email/s · 4 min left",
    );
  });

  it("reads a slow drain per minute and omits the eta while it warms up", () => {
    expect(
      stepLine(
        card({ phase: "filing", done: 2, total: 5, rate_per_sec: 0.6, eta_ms: null }),
      ),
    ).toBe("filing · matter 3 of 5 · 40% · 36 matter/min");
  });

  it("reads an hour-long eta in hours and minutes", () => {
    expect(
      stepLine(
        card({
          phase: "embedding",
          done: 9,
          total: 10,
          rate_per_sec: 1,
          eta_ms: 4_500_000,
        }),
      ),
    ).toBe("embedding · message 10 of 10 · 90% · 1 message/s · 1h 15min left");
  });

  it("keeps the asking line counts-only even when stale rate fields linger", () => {
    expect(
      stepLine(
        card({
          phase: "ask",
          done: 2,
          total: 10,
          rate_per_sec: 2.3,
          eta_ms: 240_000,
          ask: { qid: "Q03", question: "who approved?" },
        }),
      ),
    ).toBe("asking · question 3 of 10");
  });

  it("counts the asking phase's in-flight question and keeps no percent", () => {
    expect(
      stepLine(
        card({
          phase: "ask",
          done: 2,
          total: 10,
          ask: { qid: "Q03", question: "who approved?" },
        }),
      ),
    ).toBe("asking · question 3 of 10");
  });

  it("holds the asking line once the ask marker opens, before ask progress lands", () => {
    expect(
      stepLine(
        card({
          ask: { qid: "Q01", question: "who approved?" },
        }),
      ),
    ).toBeNull();
  });

  it("clamps the current item at the total when a phase sits completed", () => {
    expect(stepLine(card({ done: 159, total: 159 }))).toBe(
      "extracting · email 159 of 159 · 100%",
    );
  });

  it("stays silent without counts or for a phase outside the vocabulary", () => {
    expect(stepLine(card({ total: 0 }))).toBeNull();
    expect(stepLine(card({ phase: "starting", total: 100 }))).toBeNull();
  });
});

describe("nowLine", () => {
  it("names only the active phase's own work", () => {
    expect(
      nowLine(
        card({
          current_email: { sender: "ada@example.com", subject: "kickoff" },
        }),
      ),
    ).toEqual({ verb: "Reading", text: "ada@example.com · kickoff" });
    expect(
      nowLine(card({ phase: "filing", current_matter: "Meridian Bank" })),
    ).toEqual({ verb: "Filing", text: "Meridian Bank" });
    expect(
      nowLine(
        card({
          phase: "ask",
          ask: { qid: "Q07", question: "who approved the transfer?" },
        }),
      ),
    ).toEqual({ verb: "Asking", text: "who approved the transfer?" });
  });

  it("never lets a previous phase's email or matter pose as current work", () => {
    expect(
      nowLine(
        card({ phase: "filing", current_matter: null, current_email: { sender: "a@b.c", subject: "old" } }),
      ),
    ).toBeNull();
    expect(
      nowLine(
        card({ phase: "extracting", current_email: null, current_matter: "Meridian Bank" }),
      ),
    ).toBeNull();
  });

  it("lets the ask marker win over any mirrored pipeline fields", () => {
    expect(
      nowLine(
        card({
          current_email: { sender: "ada@example.com", subject: "kickoff" },
          current_matter: "Meridian Bank",
          ask: { qid: "Q01", question: "who approved?" },
        }),
      ),
    ).toEqual({ verb: "Asking", text: "who approved?" });
  });
});
