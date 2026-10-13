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

describe("stepLine", () => {
  it("reads phase, current item counts, then the bare percent", () => {
    const extracting = stepLine(card());
    expect(extracting).toEqual({
      phase: "extracting",
      counts: { label: "email", value: "98 of 159" },
      percent: "61%",
      rate: null,
      eta: null,
    });
    expect(stepLine(card({ phase: "filing", done: 2, total: 5 }))).toMatchObject({
      phase: "filing",
      counts: { label: "matter", value: "3 of 5" },
      percent: "40%",
    });
    expect(
      stepLine(card({ phase: "embedding", done: 9, total: 10 })),
    ).toMatchObject({
      phase: "embedding",
      counts: { label: "message", value: "10 of 10" },
      percent: "90%",
    });
  });

  it("carries the live rate and eta as value·label measures", () => {
    expect(stepLine(card({ rate_per_sec: 2.3, eta_ms: 240_000 }))).toMatchObject({
      rate: { label: "email/s", value: "2.3" },
      eta: { label: "left", value: "4 min" },
    });
  });

  it("reads a slow drain per minute and omits the eta while it warms up", () => {
    expect(
      stepLine(
        card({ phase: "filing", done: 2, total: 5, rate_per_sec: 0.6, eta_ms: null }),
      )?.rate,
    ).toEqual({ label: "matter/min", value: "36" });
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
    ).toMatchObject({
      rate: { label: "message/s", value: "1" },
      eta: { label: "left", value: "1h 15min" },
    });
  });

  it("never renders a negative rate or eta, whatever a reset sample carries", () => {
    const line = stepLine(card({ rate_per_sec: -2.1, eta_ms: -4_000 }));
    expect(line?.rate).toBeNull();
    expect(line?.eta).toBeNull();
    expect(line?.percent).toBe("61%");
  });

  it("restarts clean at a fresh phase baseline: count 1, percent zero", () => {
    expect(stepLine(card({ phase: "filing", done: 0, total: 5 }))).toMatchObject({
      phase: "filing",
      counts: { value: "1 of 5" },
      percent: "0%",
    });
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
    ).toEqual({
      phase: "asking",
      counts: { label: "question", value: "3 of 10" },
      percent: null,
      rate: null,
      eta: null,
    });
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
    ).toEqual({
      phase: "asking",
      counts: { label: "question", value: "3 of 10" },
      percent: null,
      rate: null,
      eta: null,
    });
  });

  it("keeps the pipeline's step line while the ask marker opens before ask progress lands", () => {
    // The marker promotes nothing: until ask-scoped progress lands,
    // the pipeline phase's own step line stands.
    expect(
      stepLine(
        card({
          ask: { qid: "Q01", question: "who approved?" },
        }),
      )?.phase,
    ).toBe("extracting");
  });

  it("clamps the current item at the total when a phase sits completed", () => {
    expect(stepLine(card({ done: 159, total: 159 }))?.counts).toEqual({
      label: "email",
      value: "159 of 159",
    });
    expect(stepLine(card({ done: 159, total: 159 }))?.percent).toBe("100%");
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
          last_email: { sender: "ada@example.com", subject: "kickoff" },
        }),
      ),
    ).toEqual({ verb: "Reading", text: "ada@example.com · kickoff" });
    expect(
      nowLine(card({ phase: "filing", last_matter: "Meridian Bank" })),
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

  it("never lets the other lens pose as current work", () => {
    expect(
      nowLine(
        card({ phase: "filing", last_matter: null, last_email: { sender: "a@b.c", subject: "old" } }),
      ),
    ).toBeNull();
    expect(
      nowLine(
        card({ phase: "extracting", last_email: null, last_matter: "Meridian Bank" }),
      ),
    ).toBeNull();
  });

  it("lets the ask marker win over any mirrored pipeline fields", () => {
    expect(
      nowLine(
        card({
          last_email: { sender: "ada@example.com", subject: "kickoff" },
          last_matter: "Meridian Bank",
          ask: { qid: "Q01", question: "who approved?" },
        }),
      ),
    ).toEqual({ verb: "Asking", text: "who approved?" });
  });
});
