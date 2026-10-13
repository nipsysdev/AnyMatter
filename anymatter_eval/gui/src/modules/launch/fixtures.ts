import type { RunCard, RunsDoc, ScenariosDoc } from "../engine/types";

// Shape-true live card of a single-repeat run: the UI must show no
// repeat-position language for it. The phase token is one the
// engine's pipeline drain really emits.
export const singleRepeatCardFixture: RunCard = {
  schema: "anymatter.eval.runcard",
  run_id: "single-1",
  scenario: "northlight-machine",
  owner: "gui",
  started_at_unix_ms: 1_000,
  alive_at_unix_ms: 900_000,
  repeats: 1,
  repeat: 1,
  phase: "extracting",
  done: 40,
  total: 151,
  rate_per_sec: 4.5,
  eta_ms: 125_000,
  elapsed_ms: 900_000,
  events: [],
  last_email: null,
  email_facts: [],
  facts_total: 0,
  filings_total: 0,
  last_matter: null,
  matter_emails: [],
  ask: null,
  dead: false,
};

// Shape-true engine docs for RTL tests: two scenarios, four runs
// across them, so per-scenario time costs and the selection total
// are easy to hand-check. The third scenario is one whose manifest
// could not be read — identity fields stay null, it never launches.
export const launchScenariosFixture: ScenariosDoc = {
  schema_version: 1,
  scenarios: [
    {
      id: "northlight-machine",
      display_name: "Northlight Machine",
      summary: "Long-lived office inbox with a project matter",
      corpus_size: 151,
      world_hash: "9a8b7c",
      manifest_sha256: "a".repeat(64),
      readable: true,
    },
    {
      id: "quiet-desk",
      display_name: null,
      summary: null,
      corpus_size: 42,
      world_hash: "111aaa",
      manifest_sha256: "b".repeat(64),
      readable: true,
    },
    {
      id: "broken-scenario",
      display_name: null,
      summary: null,
      corpus_size: null,
      world_hash: null,
      manifest_sha256: null,
      readable: false,
    },
  ],
};

export const launchRunsFixture: RunsDoc = {
  schema_version: 1,
  runs: [
    {
      id: "north-3",
      created: "2026-10-02T00:00:00Z",
      scenario: "northlight-machine",
      repeats_ok: 3,
      repeats_failed: 0,
      graded: true,
      duration_ms: 4_464_000,
      world_hash: "9a8b7c",
      manifest_sha256: "a".repeat(64),
    },
    {
      id: "north-2",
      created: "2026-09-28T00:00:00Z",
      scenario: "northlight-machine",
      repeats_ok: 3,
      repeats_failed: 0,
      graded: true,
      duration_ms: 4_464_000,
      world_hash: "9a8b7c",
      manifest_sha256: "a".repeat(64),
    },
    {
      id: "quiet-1",
      created: "2026-09-26T00:00:00Z",
      scenario: "quiet-desk",
      repeats_ok: 3,
      repeats_failed: 0,
      graded: true,
      duration_ms: 2_760_000,
      world_hash: "111aaa",
      manifest_sha256: "b".repeat(64),
    },
    {
      id: "north-1",
      created: "2026-09-20T00:00:00Z",
      scenario: "northlight-machine",
      repeats_ok: 3,
      repeats_failed: 0,
      graded: true,
      duration_ms: 4_464_000,
      world_hash: "9a8b7c",
      manifest_sha256: "a".repeat(64),
    },
  ],
  unreadable: [],
};
