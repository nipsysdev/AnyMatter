// Mirrors anymatter_eval/src/jsoncmd/docs.rs and run_events.rs field
// for field. The engine contract is additive on both sides: unknown
// fields arrive over time, additive fields may be absent — decode
// accordingly and never assume more than this set.

// The Rust bridge's one-shot command result.
export interface CmdOutcome {
  exit: number | null;
  stdout: string;
  stderr: string;
}

export interface ScenarioDoc {
  id: string;
  display_name: string | null;
  summary: string | null;
  corpus_size: number | null;
  world_hash: string | null;
  manifest_sha256: string | null;
  readable: boolean;
}

export interface ScenariosDoc {
  schema_version: number;
  scenarios: ScenarioDoc[];
}

export interface RunSummaryDoc {
  id: string;
  created: string;
  scenario: string;
  repeats_ok: number;
  repeats_failed: number;
  graded: boolean;
  report_path?: string;
  duration_ms: number | null;
  world_hash: string;
  manifest_sha256: string;
}

export interface RunsDoc {
  schema_version: number;
  runs: RunSummaryDoc[];
  unreadable: string[];
}

export interface ReportRunDoc {
  id: string;
  created: string;
  scenario: string;
  world_hash: string;
  manifest_sha256: string;
  git_hash: string;
  model_mode: string;
  model_acquisition: string;
  duration_ms: number | null;
  repeats_scored: number;
  repeats_skipped: number;
}

export interface DimensionDoc {
  key: string;
  label: string;
  score: number;
  per_repeat: number[];
}

export interface QuestionDoc {
  qid: string;
  per_repeat_verdicts: string[];
  cause: string;
  expected_answer?: string;
  expected_refusal?: boolean;
  per_repeat_answers?: (string | null)[];
}

export interface CoverageDoc {
  strict: number;
  strict_correct: number;
  /** Recorded-tier questions: visible, unscored. */
  recorded: number;
  no_path: number;
  no_match_literal: number;
  total: number;
}

export interface TrustCountersDoc {
  trap_inventions: number;
  missed_refusals: number;
  false_merges: number;
}

export interface OracleDoc {
  pass: boolean;
  baseline: { singletons_ami: number; one_cluster_ari: number } | null;
}

export interface ReportDoc {
  schema_version: number;
  run: ReportRunDoc;
  dimensions: DimensionDoc[];
  questions: QuestionDoc[];
  coverage: CoverageDoc;
  trust: TrustCountersDoc;
  oracle: OracleDoc;
}

export interface TrendPointDoc {
  run_id: string;
  created: string;
  world_hash: string;
  /** The run's recorded corpus generation; absent on pre-vintage runs. */
  corpus_vintage?: number | null;
  scores: Record<string, number>;
}

export interface TrendSkippedDoc {
  run_id: string;
  reason: string;
}

export interface TrendDoc {
  schema_version: number;
  scenario: string;
  last: number;
  basis: string;
  points: TrendPointDoc[];
  skipped: TrendSkippedDoc[];
}

export interface CompareDimensionDoc {
  key: string;
  label: string;
  score_a: number;
  score_b: number;
  delta: number;
  direction: "up" | "down" | "flat";
  lower_is_better: boolean;
}

export interface CompareDoc {
  schema_version: number;
  basis: string;
  vintages: {
    a: { run_id: string; world_hash: string; manifest_sha256: string };
    b: { run_id: string; world_hash: string; manifest_sha256: string };
  };
  vintage_mismatch: boolean;
  not_honest?: boolean;
  dimensions: CompareDimensionDoc[];
  questions_moved: { qid: string; verdicts_a: string[]; verdicts_b: string[] }[];
}

// The live `run --json-events` stream. Ephemeral events follow the
// additive law for EXTRA fields only; `gui_stream_end` is this app's
// own terminal line after the engine exits.
export type RunStreamEvent =
  | {
      event: "run_start";
      schema_version: number;
      scenario: string;
      repeats: number;
      cli_path: string;
      cli_channel: string;
      cli_built: string;
      model_mode: string;
      model_acquisition: string;
      manifest_path: string;
      world_hash: string;
      manifest_sha256: string;
    }
  | {
      event: "progress";
      schema_version: number;
      repeat: number;
      repeats: number;
      phase: string;
      done: number;
      total: number;
      rate_per_sec: number;
      eta_ms: number | null;
      elapsed_ms: number;
    }
  | {
      event: "repeat_done";
      schema_version: number;
      repeat: number;
      status: string;
      duration_ms: number;
      phases_ms: Record<string, number>;
    }
  | {
      event: "run_end";
      schema_version: number;
      record_path: string | null;
      report_path: string | null;
      // Older emitters predate the field: treat undefined as unknown.
      score?: string;
      exit: number;
    }
  | {
      event: "gui_stream_end";
      exit: number | null;
      stopped_by_user: boolean;
      stderr_tail: string;
    };

/// Parse one stream line; unknown event tags (a newer engine) return
/// undefined so callers skip them instead of crashing.
export function parseStreamLine(line: string): RunStreamEvent | undefined {
  let parsed: unknown;
  try {
    parsed = JSON.parse(line);
  } catch {
    return undefined;
  }
  if (typeof parsed !== "object" || parsed === null) return undefined;
  const tag = (parsed as { event?: unknown }).event;
  const known = [
    "run_start",
    "progress",
    "repeat_done",
    "run_end",
    "gui_stream_end",
  ];
  return typeof tag === "string" && known.includes(tag)
    ? (parsed as RunStreamEvent)
    : undefined;
}

// The seven graded dimensions, in engine order — the dashboard's card
// grid and every score map key follow this vocabulary.
export const DIMENSION_KEYS = [
  "classification",
  "threading",
  "matters",
  "extraction",
  "resolution",
  "ask",
  "trust",
] as const;

export type DimensionKey = (typeof DIMENSION_KEYS)[number];

// Direction knowledge lives in the engine's dimension contract, not
// in any single doc: trust is the one lower-is-better score.
export const LOWER_IS_BETTER_KEYS: ReadonlySet<string> = new Set(["trust"]);
