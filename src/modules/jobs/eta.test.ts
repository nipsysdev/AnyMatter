import { describe, expect, it } from "vitest";
import {
  EtaTracker,
  estimateEta,
  formatEta,
  MAX_SAMPLES,
  MIN_SPAN_MS,
  STALL_AFTER_MS,
  WINDOW_MS,
  jobVerb,
  selectActiveJob,
  selectRunningJob,
  type ProgressSample,
} from "./eta";
import { jobsStatus } from "./fixtures";

const T0 = 1_700_000_000_000;

function samples(
  points: Array<[processed: number, atMs: number]>,
  total = 31_000,
): ProgressSample[] {
  return points.map(([processed, atMs]) => ({ processed, total, atMs }));
}

describe("estimateEta", () => {
  it("stays estimating with fewer than the minimum sample count", () => {
    const state = estimateEta(
      samples([
        [1_000, T0],
        [2_000, T0 + MIN_SPAN_MS * 10],
      ]),
      T0 + MIN_SPAN_MS * 10,
    );
    expect(state).toEqual({ kind: "estimating" });
  });

  it("stays estimating before the samples span enough time", () => {
    const state = estimateEta(
      samples([
        [1_000, T0],
        [2_000, T0 + 1_000],
        [3_000, T0 + MIN_SPAN_MS - 1],
      ]),
      T0 + MIN_SPAN_MS - 1,
    );
    expect(state).toEqual({ kind: "estimating" });
  });

  it("computes the remaining time from the window's overall rate", () => {
    // 2,000 items over 60 s → 1/30 item per ms; 28,000 left → 840 s.
    const state = estimateEta(
      samples([
        [1_000, T0],
        [2_000, T0 + 30_000],
        [3_000, T0 + 60_000],
      ]),
      T0 + 60_000,
    );
    expect(state).toEqual({ kind: "stable", etaMs: 840_000 });
  });

  it("falls back to stalled once the job goes quiet past the stall gap", () => {
    const points: Array<[number, number]> = [
      [1_000, T0],
      [2_000, T0 + 30_000],
      [3_000, T0 + 60_000],
    ];
    const stillLive = estimateEta(
      samples(points),
      T0 + 60_000 + STALL_AFTER_MS,
    );
    expect(stillLive).toEqual({ kind: "stable", etaMs: 840_000 });

    const goneQuiet = estimateEta(
      samples(points),
      T0 + 60_000 + STALL_AFTER_MS + 1,
    );
    expect(goneQuiet).toEqual({ kind: "stalled" });
  });

  it("falls back to stalled when the window shows no net progress", () => {
    const state = estimateEta(
      samples([
        [5_000, T0],
        [5_000, T0 + 30_000],
        [5_000, T0 + 60_000],
      ]),
      T0 + 60_000,
    );
    expect(state).toEqual({ kind: "stalled" });
  });
});

describe("EtaTracker", () => {
  function job(
    processed: number,
    atMs: number,
    overrides?: { phase?: "running" | "fetching_model" | "done" | "error"; id?: "extraction_backfill" | "embedding_backfill" },
  ) {
    return {
      id: overrides?.id ?? ("extraction_backfill" as const),
      phase: overrides?.phase ?? ("running" as const),
      processed,
      total: 31_000,
      updatedAtUnixMs: atMs,
    };
  }

  it("collects one sample per observation", () => {
    const tracker = new EtaTracker();
    tracker.observe(job(1_000, T0), T0);
    tracker.observe(job(2_000, T0 + 1_000), T0 + 1_000);
    expect(tracker.samples()).toEqual([
      { processed: 1_000, total: 31_000, atMs: T0 },
      { processed: 2_000, total: 31_000, atMs: T0 + 1_000 },
    ]);
  });

  it("clears the history when the observed job changes", () => {
    const tracker = new EtaTracker();
    tracker.observe(job(1_000, T0), T0);
    tracker.observe(
      job(2_000, T0 + 1_000, { id: "embedding_backfill" }),
      T0 + 1_000,
    );
    expect(tracker.samples()).toEqual([
      { processed: 2_000, total: 31_000, atMs: T0 + 1_000 },
    ]);
  });

  it("clears the history when processed regresses", () => {
    const tracker = new EtaTracker();
    tracker.observe(job(2_000, T0), T0);
    tracker.observe(job(1_000, T0 + 1_000), T0 + 1_000);
    expect(tracker.samples()).toEqual([
      { processed: 1_000, total: 31_000, atMs: T0 + 1_000 },
    ]);
  });

  it("ignores inactive jobs and clears the history", () => {
    const tracker = new EtaTracker();
    tracker.observe(job(1_000, T0), T0);
    tracker.observe(job(2_000, T0 + 1_000, { phase: "done" }), T0 + 1_000);
    expect(tracker.samples()).toEqual([]);
    tracker.observe(job(3_000, T0 + 2_000), T0 + 2_000);
    expect(tracker.samples()).toEqual([
      { processed: 3_000, total: 31_000, atMs: T0 + 2_000 },
    ]);
  });

  it("keeps only the sliding window of recent samples", () => {
    const tracker = new EtaTracker();
    tracker.observe(job(0, T0), T0);
    const late = T0 + WINDOW_MS + 10_000;
    tracker.observe(job(1_000, late), late);
    tracker.observe(job(2_000, late + 1_000), late + 1_000);
    const kept = tracker.samples();
    expect(kept[0]?.atMs).toBe(late);
    expect(kept).toHaveLength(2);
  });

  it("caps the history at the sample ceiling", () => {
    const tracker = new EtaTracker();
    for (let i = 0; i < MAX_SAMPLES + 20; i += 1) {
      tracker.observe(job(i, T0 + i), T0 + i);
    }
    expect(tracker.samples()).toHaveLength(MAX_SAMPLES);
  });
});

describe("formatEta", () => {
  it("speaks in minutes, singular and plural", () => {
    expect(formatEta(60_000)).toBe("about 1 minute left");
    expect(formatEta(240_000)).toBe("about 4 minutes left");
  });

  it("stays honest under a minute", () => {
    expect(formatEta(0)).toBe("less than a minute left");
    expect(formatEta(44_999)).toBe("less than a minute left");
    expect(formatEta(90_000)).toBe("about 2 minutes left");
  });

  it("speaks in hours", () => {
    expect(formatEta(3_600_000)).toBe("about 1 hour left");
    expect(formatEta(7_200_000)).toBe("about 2 hours left");
    expect(formatEta(4_800_000)).toBe("about 1 h 20 min left");
  });
});

describe("selectActiveJob", () => {
  it("returns nothing when no job is running with a known total", () => {
    expect(selectActiveJob(null)).toBeNull();
    expect(selectActiveJob(jobsStatus())).toBeNull();
    expect(
      selectActiveJob(
        jobsStatus({ embedding_backfill: { phase: "running", total: 0 } }),
      ),
    ).toBeNull();
    expect(
      selectActiveJob(
        jobsStatus({ extraction_backfill: { phase: "done" } }),
      ),
    ).toBeNull();
  });

  it("prefers the most recently updated runner", () => {
    const status = jobsStatus({
      extraction_backfill: {
        phase: "running",
        processed: 1,
        total: 2,
        updatedAtUnixMs: T0,
      },
      embedding_backfill: {
        phase: "fetching_model",
        processed: 2,
        total: 10,
        updatedAtUnixMs: T0 + 5_000,
      },
    });
    expect(selectActiveJob(status)?.id).toBe("embedding_backfill");
  });

  it("breaks a recency tie deterministically on the earlier slot", () => {
    const status = jobsStatus({
      extraction_backfill: {
        phase: "running",
        processed: 1,
        total: 2,
        updatedAtUnixMs: T0,
      },
      embedding_backfill: {
        phase: "running",
        processed: 2,
        total: 10,
        updatedAtUnixMs: T0,
      },
    });
    expect(selectActiveJob(status)?.id).toBe("extraction_backfill");
  });
});

describe("selectRunningJob", () => {
  it("follows a runner even before its total is known", () => {
    expect(selectRunningJob(null)).toBeNull();
    expect(selectRunningJob(jobsStatus())).toBeNull();
    expect(
      selectRunningJob(
        jobsStatus({ extraction_backfill: { phase: "running", total: 0 } }),
      )?.id,
    ).toBe("extraction_backfill");
    expect(
      selectRunningJob(
        jobsStatus({
          embedding_backfill: { phase: "fetching_model", total: 0 },
        }),
      )?.id,
    ).toBe("embedding_backfill");
  });

  it("ignores jobs that are not actively running", () => {
    expect(
      selectRunningJob(
        jobsStatus({
          extraction_backfill: { phase: "done", total: 10 },
          embedding_backfill: { phase: "error", total: 10 },
        }),
      ),
    ).toBeNull();
  });

  it("prefers the most recently updated runner", () => {
    const status = jobsStatus({
      extraction_backfill: {
        phase: "running",
        updatedAtUnixMs: T0,
      },
      embedding_backfill: {
        phase: "running",
        updatedAtUnixMs: T0 + 5_000,
      },
    });
    expect(selectRunningJob(status)?.id).toBe("embedding_backfill");
  });
});

describe("jobVerb", () => {
  it("reads an import and indexes the semantic index", () => {
    expect(jobVerb("extraction_backfill")).toBe("Reading");
    expect(jobVerb("embedding_backfill")).toBe("Indexing");
  });
});
