import { describe, expect, it } from "vitest";
import type { TrendPointDoc } from "../engine/types";
import { gateHeadline, gateOf, windowScoresFor } from "./gates";

let pointSeq = 0;

function point(scores: Record<string, number>): TrendPointDoc {
  pointSeq += 1;
  return {
    run_id: `point-${String(pointSeq)}`,
    created: "2026-10-01T00:00:00Z",
    world_hash: "w",
    scores,
  };
}

describe("gateOf", () => {
  it("reads ready at or above the bar", () => {
    expect(gateOf("threading", 0.9, [0.7])).toEqual({
      state: "ready",
      margin: null,
    });
    expect(gateOf("threading", 0.95, [0.9])).toEqual({
      state: "ready",
      margin: null,
    });
  });

  it("reads not-yet with the distance to the bar", () => {
    const result = gateOf("extraction", 0.54, [0.54]);
    expect(result.state).toBe("not-yet");
    expect(result.margin).toBeCloseTo(0.21, 5);
  });

  it("reads regressed when the bar was held earlier in the window", () => {
    const regressed = gateOf("ask", 0.5, [0.5, 0.75, 0.75]);
    expect(regressed.state).toBe("regressed");
    expect(regressed.margin).toBeCloseTo(0.2, 5);
    // Never held: plain not-yet.
    const neverHeld = gateOf("ask", 0.5, [0.5, 0.6, 0.65]);
    expect(neverHeld.state).toBe("not-yet");
    expect(neverHeld.margin).toBeCloseTo(0.2, 5);
  });

  it("treats trust as ready only at zero violations", () => {
    expect(gateOf("trust", 0, [0])).toEqual({ state: "ready", margin: null });
    expect(gateOf("trust", 2, [0, 0])).toEqual({
      state: "regressed",
      margin: 2,
    });
    expect(gateOf("trust", 1, [1])).toEqual({
      state: "not-yet",
      margin: 1,
    });
  });

  it("stays honest without a score or without a bar", () => {
    expect(gateOf("extraction", null, [])).toEqual({
      state: "not-yet",
      margin: null,
    });
  });
});

describe("gateHeadline", () => {
  it("counts the ready capabilities and names regressions", () => {
    const headline = gateHeadline([
      { key: "a", label: "A", result: { state: "ready", margin: null } },
      { key: "b", label: "B", result: { state: "not-yet", margin: 0.2 } },
      {
        key: "c",
        label: "C",
        result: { state: "regressed", margin: 0.1 },
      },
    ]);
    expect(headline).toBe(
      "Prod-ready: 1 of 3 capabilities at the bar — regressed: C",
    );
  });

  it("omits the regression tail when none regressed", () => {
    expect(
      gateHeadline([
        { key: "a", label: "A", result: { state: "ready", margin: null } },
      ]),
    ).toBe("Prod-ready: 1 of 1 capabilities at the bar");
  });
});

describe("windowScoresFor", () => {
  it("separates the latest from the window", () => {
    const points = [
      point({ extraction: 0.5 }),
      point({ extraction: 0.6 }),
      point({}),
      point({ extraction: 0.7 }),
    ];
    expect(windowScoresFor(points, "extraction")).toEqual({
      latest: 0.7,
      window: [0.5, 0.6, 0.7],
    });
  });
});
