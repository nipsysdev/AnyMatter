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

// One extracted fact row of the live card's bounded facts tail.
export interface CardFact {
  kind: string;
  subject: string;
  predicate: string;
  value: string;
}

// The typed answer value of the last answered question — the
// engine's AskFormValueDoc shape family: the kind names which
// payload is present.
export interface CardAskValue {
  kind: string | null;
  date: string | null;
  number: number | null;
  text: string | null;
}

// The last answered question with its answer, the typed value, the
// tool that answered, and the routed language. Written once per
// answered question and never cleared: it survives the ask loop
// until the card's own death, and is absent until the first answer
// completes.
export interface CardAskLast {
  qid: string;
  question: string;
  /** Explicit null on a failed or formless ask — never a "" line. */
  answer: string | null;
  value: CardAskValue | null;
  tool: string;
  /** Explicit null when the ask had no routed language. */
  lang: string | null;
}

// One live run card, exactly the backend's runcards.rs envelope plus
// its derived `dead` verdict. The backend republishes the full list
// on every change; a card whose run ended cleanly is deleted by the
// engine, so a vanished card is a clean finish and a dead card is an
// abrupt one.
export interface RunCard {
  schema: string;
  run_id: string;
  scenario: string;
  /** "gui" means this app spawned the run; anything else is external. */
  owner: string;
  started_at_unix_ms: number;
  alive_at_unix_ms: number;
  repeats: number;
  repeat: number;
  phase: string;
  done: number;
  total: number;
  rate_per_sec: number;
  eta_ms: number | null;
  elapsed_ms: number;
  /** Bounded tail of the engine's event log lines, oldest first. */
  events: string[];
  /** The last email whose extraction completed. */
  last_email: { sender: string; subject: string } | null;
  /** That email's facts, replaced wholesale at each completion. */
  email_facts: CardFact[];
  /** Total facts extracted so far in the run. */
  facts_total: number;
  /** Total messages filed so far in the run. */
  filings_total: number;
  /** The matter of the last filing. */
  last_matter: string | null;
  /** Subjects filed into that matter, oldest first. */
  matter_emails: string[];
  /** The question currently being answered, while one runs. */
  ask: { qid: string; question: string } | null;
  /**
   * The freshest completed answer, swapped in only when the next
   * answer lands. Absent on cards written before the field existed,
   * hence optional like every additive wire field.
   */
  ask_last?: CardAskLast | null;
  dead: boolean;
}

// How a GUI-spawned run's process ended, from the backend's own
// plumbing (runs://owned-ended).
export interface OwnedEndedWire {
  exit: number | null;
  stopped_by_user: boolean;
  stderr_tail: string;
}

// The same outcome as the store holds it — the wire casing is
// normalized once, at the ingest boundary. The run id is a GUI-side
// attachment: the backend wire carries no identity, so the store
// stamps in the owned card's run_id (the run record's file stem)
// while it is still on the whiteboard.
export interface OwnedEndedOutcome {
  exit: number | null;
  stoppedByUser: boolean;
  stderrTail: string;
  runId: string | null;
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
