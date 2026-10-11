import { describe, expect, it } from "vitest";
import type { TrendPointDoc } from "../engine/types";
import {
  markerLabel,
  movementOf,
  movementsOf,
  spanLabel,
  verdictSentence,
  vintageMarkers,
} from "./arrows";

function point(
  created: string,
  worldHash: string,
  scores: Record<string, number>,
  corpusVintage?: number,
): TrendPointDoc {
  return {
    run_id: created,
    created,
    world_hash: worldHash,
    ...(corpusVintage === undefined ? {} : { corpus_vintage: corpusVintage }),
    scores,
  };
}

describe("movementOf", () => {
  it("compares the newest score against the mean of the prior runs", () => {
    const points = [
      point("a", "w", { extraction: 0.6 }),
      point("b", "w", { extraction: 0.62 }),
      point("c", "w", { extraction: 0.7 }),
    ];
    const movement = movementOf(points, "extraction");
    expect(movement.delta).toBeCloseTo(0.09, 5);
    expect(movement.word).toBe("improving");
  });

  it("flips direction for the lower-is-better trust score", () => {
    const points = [
      point("a", "w", { trust: 2.0 }),
      point("b", "w", { trust: 2.0 }),
      point("c", "w", { trust: 1.0 }),
    ];
    expect(movementOf(points, "trust").word).toBe("improving");
    const worse = [
      point("a", "w", { trust: 1.0 }),
      point("b", "w", { trust: 1.0 }),
      point("c", "w", { trust: 2.0 }),
    ];
    expect(movementOf(worse, "trust").word).toBe("slipping");
  });

  it("holds steady inside the noise band and yields no arrow on a single run", () => {
    const steady = [
      point("a", "w", { ask: 0.5 }),
      point("b", "w", { ask: 0.505 }),
    ];
    expect(movementOf(steady, "ask").word).toBe("steady");
    const single = [point("a", "w", { ask: 0.5 })];
    expect(movementOf(single, "ask").word).toBeNull();
    expect(movementOf(single, "ask").delta).toBeNull();
  });

  it("skips runs that lack the dimension instead of treating it as zero", () => {
    const points = [
      point("a", "w", { extraction: 0.6 }),
      point("b", "w", {}),
      point("c", "w", { extraction: 0.7 }),
    ];
    const movement = movementOf(points, "extraction");
    expect(movement.delta).toBeCloseTo(0.1, 5);
    expect(movement.word).toBe("improving");
  });

  it("yields no arrow when the newest run lacks the dimension", () => {
    const points = [
      point("a", "w", { extraction: 0.6 }),
      point("b", "w", { extraction: 0.7 }),
      point("c", "w", {}),
    ];
    const movement = movementOf(points, "extraction");
    expect(movement.word).toBeNull();
    expect(movement.delta).toBeNull();
  });
});

describe("verdictSentence", () => {
  it("counts the words and names every slipping capability", () => {
    const sentence = verdictSentence([
      { label: "Email Classification", word: "improving" },
      { label: "Ask Answers", word: "slipping" },
      { label: "Never invents", word: "steady" },
    ]);
    expect(sentence).toBe(
      "Overall: steady — 1 improving · 1 steady · 1 slipping: Ask Answers",
    );
  });

  it("goes overall slipping when regressions outnumber improvements", () => {
    const sentence = verdictSentence([
      { label: "A", word: "improving" },
      { label: "B", word: "slipping" },
      { label: "C", word: "slipping" },
    ]);
    expect(sentence).toContain("Overall: slipping — 1 improving · 0 steady · 2 slipping: B, C");
  });

  it("stays null until at least one arrow exists", () => {
    expect(verdictSentence([{ label: "A", word: null }])).toBeNull();
  });
});

describe("vintageMarkers", () => {
  it("marks every world-hash change between consecutive runs", () => {
    const points = [
      point("a", "hash-one", {}),
      point("b", "hash-one", {}),
      point("c", "hash-two", {}),
      point("d", "hash-two", {}),
    ];
    expect(vintageMarkers(points)).toEqual([
      { atIndex: 2, stamp: "hash-t", vintage: null },
    ]);
  });

  it("carries the corpus generation of the run at the boundary", () => {
    const points = [
      point("a", "hash-one", {}, 2),
      point("b", "hash-two", {}, 5),
    ];
    expect(vintageMarkers(points)).toEqual([
      { atIndex: 1, stamp: "hash-t", vintage: 5 },
    ]);
  });

  it("labels the marker with the boundary run's vintage value", () => {
    expect(
      markerLabel({ atIndex: 1, stamp: "9a8b7c", vintage: 5 }),
    ).toBe("inbox 9a8b7c · vintage 5");
    // Pre-vintage runs carry no generation, so the label stays stamp-only.
    expect(markerLabel({ atIndex: 1, stamp: "9a8b7c", vintage: null })).toBe(
      "inbox 9a8b7c",
    );
  });
});

describe("spanLabel", () => {
  it("writes the run count and the covered dates", () => {
    const trend = {
      schema_version: 1,
      scenario: "north",
      last: 20,
      basis: "mean-of-ok-repeats",
      points: [
        point("2026-08-28T10:00:00Z", "w", {}),
        point("2026-10-03T09:00:00Z", "w", {}),
      ],
      skipped: [],
    };
    expect(spanLabel(trend)).toBe("last 2 runs on this inbox · Aug 28 → Oct 3");
  });

  it("names skipped runs instead of hiding them", () => {
    const trend = {
      schema_version: 1,
      scenario: "north",
      last: 20,
      basis: "mean-of-ok-repeats",
      points: [point("2026-10-02T09:00:00Z", "w", {})],
      skipped: [{ run_id: "old", reason: "vintage-mismatch" }],
    };
    expect(spanLabel(trend)).toBe(
      "last 1 runs on this inbox · Oct 2 · 1 earlier runs not comparable",
    );
  });
});

describe("movementsOf", () => {
  it("computes one movement per requested dimension key", () => {
    const points = [
      point("a", "w", { ask: 0.4, trust: 1 }),
      point("b", "w", { ask: 0.5, trust: 2 }),
    ];
    const all = movementsOf(points, ["ask", "trust"]);
    expect(all.map((m) => m.key)).toEqual(["ask", "trust"]);
    expect(all[0]?.word).toBe("improving");
    expect(all[1]?.word).toBe("slipping");
  });
});

describe("corpus vintage partition", () => {
  it("yields no arrow when the newest run started a new corpus vintage", () => {
    const points = [
      point("a", "w", { extraction: 0.6 }, 1),
      point("b", "w", { extraction: 0.9 }, 1),
      point("c", "w", { extraction: 0.1 }, 3),
    ];
    const movement = movementsOf(points, ["extraction"])[0];
    expect(movement?.word).toBeNull();
    expect(movement?.delta).toBeNull();
  });

  it("yields no cross arrows on a v1/v3 interleaving", () => {
    const points = [
      point("a", "w", { extraction: 0.6 }, 1),
      point("b", "w", { extraction: 0.7 }, 3),
      point("c", "w", { extraction: 0.8 }, 1),
      point("d", "w", { extraction: 0.9 }, 3),
    ];
    expect(movementsOf(points, ["extraction"])[0]?.word).toBeNull();
  });

  it("refills from same-vintage runs only", () => {
    const points = [
      point("a", "w", { extraction: 0.1 }, 1),
      point("b", "w", { extraction: 0.2 }, 1),
      point("c", "w", { extraction: 0.5 }, 3),
      point("d", "w", { extraction: 0.7 }, 3),
    ];
    const movement = movementsOf(points, ["extraction"])[0];
    // The newest score against the mean of its vintage's prior runs
    // alone — the v1 history never pulls it.
    expect(movement?.delta).toBeCloseTo(0.2, 5);
    expect(movement?.word).toBe("improving");
  });

  it("treats runs without the field as one shared legacy bucket", () => {
    const points = [
      point("a", "w", { extraction: 0.6 }),
      point("b", "w", { extraction: 0.7 }),
      point("c", "w", { extraction: 0.9 }, 3),
    ];
    expect(movementsOf(points, ["extraction"])[0]?.word).toBeNull();
    const refilled = [...points, point("d", "w", { extraction: 0.95 }, 3)];
    const movement = movementsOf(refilled, ["extraction"])[0];
    expect(movement?.delta).toBeCloseTo(0.05, 5);
    expect(movement?.word).toBe("improving");
  });

  it("keeps world-hash markers alongside the vintage reset", () => {
    const points = [
      point("a", "hash-one", { extraction: 0.6 }, 1),
      point("b", "hash-two", { extraction: 0.1 }, 3),
    ];
    expect(vintageMarkers(points)).toEqual([
      { atIndex: 1, stamp: "hash-t", vintage: 3 },
    ]);
    expect(movementsOf(points, ["extraction"])[0]?.word).toBeNull();
  });
});
