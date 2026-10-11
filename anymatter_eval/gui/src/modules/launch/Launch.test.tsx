import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { RunCard, RunSummaryDoc, RunsDoc } from "../engine/types";
import { $page } from "../nav/store";
import {
  ingestCards,
  ingestOwnedEnded,
  refreshLiveCards,
  resetLiveRun,
} from "../runs/live";
import {
  launchRunsFixture,
  launchScenariosFixture,
  singleRepeatCardFixture,
} from "./fixtures";
import { $launchQueue } from "./queue";
import { $launchData } from "./store";
import Launch from "./Launch";

// mockIPC stands in for every engine call; run_start only records the
// scenario — the tests drive the card store through its ingest
// functions, so the queue advances on hand-set owned-ended outcomes
// with no real timers. Each branch returns the shape its real invoke
// would, so the handler's return type is unknown by construction.
function mockEngine(liveCards: RunCard[] = [], runsDoc: RunsDoc = launchRunsFixture) {
  const started: string[] = [];
  let stopCalls = 0;
  let engineCmds = 0;
  mockIPC((cmd, args): unknown => {    if (cmd === "engine_cmd") {
      engineCmds += 1;
      const subcommand = (args as { args: string[] }).args[0];
      const docs: Record<string, unknown> = {
        scenarios: launchScenariosFixture,
        runs: runsDoc,
      };
      if (subcommand === undefined || !(subcommand in docs)) {
        return { exit: 1, stdout: "", stderr: "unused" };
      }
      return { exit: 0, stdout: JSON.stringify(docs[subcommand]), stderr: "" };
    }
    if (cmd === "run_start") {
      started.push((args as { scenario: string }).scenario);
      return null;
    }
    if (cmd === "run_stop") {
      stopCalls += 1;
      return true;
    }
    if (cmd === "live_run_cards") return liveCards;
    return null;
  });
  return {
    started,
    stopCalls: () => stopCalls,
    engineCmds: () => engineCmds,
  };
}

function card(overrides: Partial<RunCard> = {}): RunCard {
  return {
    schema: "anymatter.eval.runcard",
    run_id: "own-1",
    scenario: "northlight-machine",
    owner: "gui",
    started_at_unix_ms: 1_000,
    alive_at_unix_ms: 900_000,
    repeats: 3,
    repeat: 1,
    phase: "extracting",
    done: 40,
    total: 151,
    rate_per_sec: 4.5,
    eta_ms: 125_000,
    elapsed_ms: 900_000,
    events: [],
    current_email: null,
    current_matter: null,
    facts_tail: [],
    ask: null,
    dead: false,
    ...overrides,
  };
}

const foreignCard = (overrides: Partial<RunCard> = {}) =>
  card({ run_id: "ext-1", owner: "terminal", ...overrides });

const tail = (count: number): string[] =>
  Array.from({ length: count }, (_, index) => `generate ${String(100 + index)}/151`);

// A runs doc whose newest record is the owned card's run id, so the
// ended summary's record fetch resolves.
function runsWith(runOverrides: Partial<RunSummaryDoc>): RunsDoc {
  return {
    schema_version: 1,
    runs: [
      {
        id: "own-1",
        created: "2026-10-02T00:00:00Z",
        scenario: "northlight-machine",
        repeats_ok: 2,
        repeats_failed: 0,
        graded: true,
        duration_ms: 600_000,
        world_hash: "9a8b7c",
        manifest_sha256: "a".repeat(64),
        ...runOverrides,
      },
    ],
    unreadable: [],
  };
}

const repeatDoneLine = (repeat: number, status: string): string =>
  JSON.stringify({
    event: "repeat_done",
    schema_version: 1,
    repeat,
    status,
    duration_ms: 60_000,
    phases_ms: {},
  });

beforeEach(() => {
  $launchData.set({ status: "loading" });
  $launchQueue.set({ remaining: [], done: [] });
  resetLiveRun();
});

afterEach(() => {
  // A failed assertion can leave the queue drain suspended waiting
  // for a terminal outcome; end it so the next test starts idle.
  ingestOwnedEnded({ exit: null, stopped_by_user: false, stderr_tail: "" });
  resetLiveRun();
  vi.restoreAllMocks();
});

describe("Launch", () => {
  it("lists scenarios with corpus size, time cost, and a summed selection total", async () => {
    mockEngine();
    const user = userEvent.setup();

    render(<Launch />);

    expect(await screen.findByText("Northlight Machine")).toBeInTheDocument();
    expect(screen.getByText("quiet-desk")).toBeInTheDocument();
    expect(screen.getByText("151 emails · ~25 min")).toBeInTheDocument();
    expect(screen.getByText("42 emails · ~15 min")).toBeInTheDocument();
    // Pre-selected: the newest run's scenario.
    expect(screen.getByText("1 scenario · ~25 min")).toBeInTheDocument();

    await user.click(screen.getByRole("checkbox", { name: /quiet-desk/ }));
    expect(screen.getByText("2 scenarios · ~40 min")).toBeInTheDocument();
  });

  it("lists an unreadable scenario greyed, unclickable, with its reason", async () => {
    mockEngine();
    const user = userEvent.setup();

    render(<Launch />);

    expect(await screen.findByText("Northlight Machine")).toBeInTheDocument();
    expect(screen.getByText("manifest unreadable")).toBeInTheDocument();

    const broken = screen.getByRole("checkbox", { name: /broken-scenario/ });
    // Base UI's checkbox renders the ARIA disabled state, not the
    // HTML attribute.
    expect(broken).toHaveAttribute("aria-disabled", "true");
    await user.click(broken);
    // The default pick is untouched: the click never registered.
    expect(screen.getByText("1 scenario · ~25 min")).toBeInTheDocument();
  });

  it("names the failed repeat while the run is live", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          events: [
            repeatDoneLine(0, "ok"),
            repeatDoneLine(1, "failed"),
            "generate 40/151",
          ],
        }),
      ]);
    });

    expect(await screen.findAllByText("repeat 2 failed")).toHaveLength(2);
    // One match is the verdict line, one the formatted log line; an
    // ok repeat_done names nothing as failed.
    expect(screen.queryByText("repeat 1 failed")).not.toBeInTheDocument();
  });

  it("renders the event tail as readable lines with a raw fallback", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    const runStart = (scenario: string | null): string =>
      JSON.stringify({
        event: "run_start",
        schema_version: 1,
        ...(scenario === null ? {} : { scenario }),
        repeats: 3,
      });
    const progress = (overrides: Record<string, unknown>): string =>
      JSON.stringify({
        event: "progress",
        schema_version: 1,
        repeat: 0,
        repeats: 3,
        ...overrides,
      });

    act(() => {
      ingestCards([
        card({
          events: [
            runStart("northlight-machine"),
            runStart(null),
            progress({
              phase: "extracting",
              done: 34,
              total: 149,
              rate_per_sec: 2.1,
            }),
            progress({ phase: "ask", done: 4, total: 10, rate_per_sec: 0 }),
            repeatDoneLine(0, "ok"),
            JSON.stringify({
              event: "run_end",
              schema_version: 1,
              record_path: null,
              report_path: null,
              score: "ok",
              exit: 0,
            }),
            "not json at all",
            JSON.stringify({ event: "run_middle", schema_version: 1 }),
          ],
        }),
      ]);
    });

    expect(
      await screen.findByText("run started — northlight-machine"),
    ).toBeInTheDocument();
    expect(screen.getByText("run started")).toBeInTheDocument();
    expect(screen.getByText("extracting 34/149 · 2/s")).toBeInTheDocument();
    // A zero rate renders no rate suffix.
    expect(screen.getByText("ask 4/10")).toBeInTheDocument();
    expect(screen.getByText("repeat 1 ok")).toBeInTheDocument();
    expect(screen.getByText("run ended — ok")).toBeInTheDocument();
    // Unparseable and unknown lines stay raw.
    expect(screen.getByText("not json at all")).toBeInTheDocument();
    expect(
      screen.getByText('{"event":"run_middle","schema_version":1}'),
    ).toBeInTheDocument();
  });

  it("shows the replacing now line: reading, filing, then asking", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({ current_email: { sender: "ada@example.com", subject: "kickoff" } }),
      ]);
    });
    expect(
      await screen.findByText("Reading · ada@example.com · kickoff"),
    ).toBeInTheDocument();

    act(() => {
      ingestCards([
        card({ current_email: null, current_matter: "Meridian Bank Migration" }),
      ]);
    });
    expect(
      await screen.findByText("Filing · Meridian Bank Migration"),
    ).toBeInTheDocument();
    expect(screen.queryByText(/Reading · /)).not.toBeInTheDocument();

    act(() => {
      ingestCards([
        card({
          current_email: { sender: "ada@example.com", subject: "kickoff" },
          ask: { qid: "Q07", question: "who approved the transfer?" },
        }),
      ]);
    });
    expect(
      await screen.findByText("Asking · who approved the transfer?"),
    ).toBeInTheDocument();
    expect(screen.getByText("Q07")).toBeInTheDocument();
    expect(screen.queryByText(/Reading · /)).not.toBeInTheDocument();
  });

  it("renders the facts tail newest-last and drops it when empty", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          facts_tail: [
            {
              kind: "person",
              subject: "Ada Lovelace",
              predicate: "works_for",
              value: "Meridian Bank",
            },
            {
              kind: "money",
              subject: "E045",
              predicate: "amount",
              value: "$12,000",
            },
          ],
        }),
      ]);
    });

    const oldest = screen.getByText(
      "person · Ada Lovelace · works_for · Meridian Bank",
    );
    const newest = screen.getByText("money · E045 · amount · $12,000");
    expect(oldest.compareDocumentPosition(newest) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    act(() => {
      ingestCards([card({ facts_tail: [] })]);
    });
    expect(
      screen.queryByText("money · E045 · amount · $12,000"),
    ).not.toBeInTheDocument();
  });

  it("orders the header, whole-run bar, step bar, and caption on the card", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          repeats: 3,
          repeat: 2,
          phase: "ask",
          done: 2,
          total: 10,
          eta_ms: 4_500_000,
        }),
      ]);
    });

    // Ask is step 4 of 4, 2/10 through: repeat 2 of 3 sits at
    // (1 + (3 + 0.2) / 4) / 3 = 60% of the run.
    const whole = await screen.findByRole("progressbar", {
      name: "whole run",
    });
    expect(whole).toHaveAttribute("aria-valuenow", "60");
    expect(
      screen.getByRole("progressbar", { name: "ask phase" }),
    ).toBeInTheDocument();
    // The header carries position and elapsed time; nothing names the
    // whole-run bar.
    expect(
      screen.getByText("repeat 2 of 3 · step 4 of 4 · running for 15min"),
    ).toBeInTheDocument();
    expect(screen.queryByText(/whole run/)).not.toBeInTheDocument();
    // The caption reads the step bar's own percent, with the rate and
    // an hour-scale ETA.
    expect(
      screen.getByText("ask · 20% · 5/s · ETA 1:15:00"),
    ).toBeInTheDocument();
  });

  it("renders the header and caption for a single-repeat run mid-pipeline", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({ repeats: 1, repeat: 1, phase: "filing", done: 1, total: 5 }),
      ]);
    });

    // Filing is step 2 of 4, 1/5 through: (1 + 0.2) / 4 = 30% of a
    // single-repeat run, so no repeat prefix on the header.
    const whole = await screen.findByRole("progressbar", {
      name: "whole run",
    });
    expect(whole).toHaveAttribute("aria-valuenow", "30");
    expect(
      screen.getByText("step 2 of 4 · running for 15min"),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("progressbar", { name: "filing phase" }),
    ).toBeInTheDocument();
    expect(
      screen.getByText("filing · 20% · 5/s · ETA 2:05"),
    ).toBeInTheDocument();
  });

  it("falls back to the repeat fraction for a phase outside the step list", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          repeats: 3,
          repeat: 2,
          phase: "starting",
          done: 50,
          total: 100,
          elapsed_ms: 3_900_000,
        }),
      ]);
    });

    // The card's pre-tick token claims no step position: the old
    // repeat-based fraction (1 + 0.5) / 3 = 50% stands in, the header
    // drops the step part, and an hour of running reads in hours.
    const whole = await screen.findByRole("progressbar", {
      name: "whole run",
    });
    expect(whole).toHaveAttribute("aria-valuenow", "50");
    expect(
      screen.getByText("repeat 2 of 3 · running for 1h 05min"),
    ).toBeInTheDocument();
    expect(screen.queryByText(/step \d of \d/)).not.toBeInTheDocument();
    expect(
      screen.getByText("starting · 50% · 5/s · ETA 2:05"),
    ).toBeInTheDocument();
  });

  it("recovers the live run from the card list on mount", async () => {
    const engine = mockEngine([card()]);
    render(<Launch />);
    await act(async () => {
      await refreshLiveCards();
    });

    expect(await screen.findByText(/running for/)).toBeInTheDocument();
    expect(
      screen.getByText("repeat 1 of 3 · step 1 of 4 · running for 15min"),
    ).toBeInTheDocument();
    expect(screen.getByText("owned")).toBeInTheDocument();
    expect(screen.queryByText(/started from/)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Stop" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Start" })).toBeDisabled();
    expect(engine.started).toEqual([]);
  });

  it("runs the selected queue in order and reports the total", async () => {
    const engine = mockEngine();
    const user = userEvent.setup();

    render(<Launch />);
    await screen.findByText("Northlight Machine");
    await user.click(screen.getByRole("checkbox", { name: /quiet-desk/ }));
    await user.click(screen.getByRole("button", { name: "Start" }));

    await waitFor(() => {
      expect(engine.started).toEqual(["northlight-machine"]);
    });
    act(() => {
      ingestOwnedEnded({ exit: 0, stopped_by_user: false, stderr_tail: "" });
    });

    await waitFor(() => {
      expect(engine.started).toEqual(["northlight-machine", "quiet-desk"]);
    });
    act(() => {
      ingestOwnedEnded({ exit: 0, stopped_by_user: false, stderr_tail: "" });
    });

    expect(await screen.findByText("Done — 2 runs recorded")).toBeInTheDocument();
    expect(screen.getByText("northlight-machine — recorded")).toBeInTheDocument();
    expect(screen.getByText("quiet-desk — recorded")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Back to dashboard" }));
    expect($page.get()).toEqual({ kind: "dashboard" });
  });

  it("shows the owned run card with the last eight log lines", async () => {
    const engine = mockEngine();
    const user = userEvent.setup();

    render(<Launch />);
    await screen.findByText("Northlight Machine");
    await user.click(screen.getByRole("button", { name: "Start" }));

    await waitFor(() => {
      expect(engine.started).toEqual(["northlight-machine"]);
    });
    act(() => {
      ingestCards([card({ events: tail(10) })]);
    });

    expect(
      screen.getByText("repeat 1 of 3 · step 1 of 4 · running for 15min"),
    ).toBeInTheDocument();
    expect(
      screen.getByText("extracting · 26% · 5/s · ETA 2:05"),
    ).toBeInTheDocument();
    expect(
      screen.queryByText("generate 100/151"),
    ).not.toBeInTheDocument();
    expect(screen.getByText("generate 109/151")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Stop" })).toBeInTheDocument();

    act(() => {
      ingestOwnedEnded({ exit: 0, stopped_by_user: false, stderr_tail: "" });
    });
    expect(await screen.findByText("Run finished.")).toBeInTheDocument();
  });

  it("shows a foreign run watch-only: full display, no stop", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([foreignCard({ events: tail(3) })]);
    });

    expect(
      screen.getByText("repeat 1 of 3 · step 1 of 4 · running for 15min"),
    ).toBeInTheDocument();
    expect(screen.getByText("watched")).toBeInTheDocument();
    expect(screen.queryByText(/started from/)).not.toBeInTheDocument();
    expect(screen.getByText("generate 102/151")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Start" })).toBeDisabled();
    expect(
      screen.queryByRole("button", { name: "Stop" }),
    ).not.toBeInTheDocument();
  });

  it("marks a dead card as an abrupt end once nothing is live", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    const at = new Date(1_760_123_456_789);
    const clock = `${String(at.getHours()).padStart(2, "0")}:${String(at.getMinutes()).padStart(2, "0")}`;
    act(() => {
      ingestCards([foreignCard({ dead: true, alive_at_unix_ms: at.getTime() })]);
    });

    // No record carries the foreign card's run id, so the abrupt
    // line is all that is known.
    expect(
      await screen.findByText(`northlight-machine — ended abruptly at ${clock}`),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Stop" }),
    ).not.toBeInTheDocument();
  });

  it("reads a dead card's run record as the real outcome", async () => {
    mockEngine(
      [],
      runsWith({ repeats_ok: 2, repeats_failed: 1, graded: true }),
    );
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([card({ dead: true })]);
    });

    expect(
      await screen.findByText(
        "northlight-machine — heartbeats lost — finished failed.",
      ),
    ).toBeInTheDocument();
    expect(
      screen.queryByText(/ended abruptly/),
    ).not.toBeInTheDocument();
  });

  it("reads a dead card's clean record as finished ok", async () => {
    mockEngine([], runsWith({ repeats_ok: 3, repeats_failed: 0, graded: true }));
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([card({ dead: true })]);
    });

    expect(
      await screen.findByText(
        "northlight-machine — heartbeats lost — finished ok.",
      ),
    ).toBeInTheDocument();
  });

  it("shows no repeat-position language for a single-repeat run", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([singleRepeatCardFixture]);
    });

    expect(await screen.findByText(/running for/)).toBeInTheDocument();
    expect(screen.queryByText(/repeat \d of \d/)).not.toBeInTheDocument();
  });

  it("reports each owned end: finished, stopped, and failed", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestOwnedEnded({ exit: 0, stopped_by_user: false, stderr_tail: "" });
    });
    // Each end also triggers a history refresh, which flips the page
    // through loading before the summary settles.
    expect(await screen.findByText("Run finished.")).toBeInTheDocument();

    act(() => {
      ingestOwnedEnded({ exit: null, stopped_by_user: true, stderr_tail: "" });
    });
    expect(await screen.findByText("Stopped by user.")).toBeInTheDocument();

    act(() => {
      ingestOwnedEnded({ exit: 1, stopped_by_user: false, stderr_tail: "boom" });
    });
    expect(await screen.findByText("boom")).toBeInTheDocument();
  });

  it("reads the run record's failed outcome into the ended summary", async () => {
    mockEngine(
      [],
      runsWith({ repeats_ok: 2, repeats_failed: 1, graded: true }),
    );
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([card()]);
    });
    act(() => {
      ingestOwnedEnded({ exit: 0, stopped_by_user: false, stderr_tail: "" });
    });

    // Exit 0 alone reads as a clean finish; the record's failed
    // repeat is what says otherwise.
    expect(
      await screen.findByText("Run finished — outcome failed."),
    ).toBeInTheDocument();
  });

  it("reads the run record's ok outcome into the ended summary", async () => {
    mockEngine([], runsWith({ repeats_ok: 3, repeats_failed: 0, graded: true }));
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([card()]);
    });
    act(() => {
      ingestOwnedEnded({ exit: 0, stopped_by_user: false, stderr_tail: "" });
    });

    expect(
      await screen.findByText("Run finished — outcome ok."),
    ).toBeInTheDocument();
  });

  it("refreshes the records when a foreign run finishes cleanly", async () => {
    const engine = mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([foreignCard()]);
    });
    const before = engine.engineCmds();
    expect(before).toBeGreaterThan(0); // the initial page load

    act(() => {
      ingestCards([]);
    });
    await waitFor(() => {
      expect(engine.engineCmds()).toBeGreaterThan(before);
    });
  });

  it("stops mid-queue: kills the run and clears the remaining queue", async () => {
    const engine = mockEngine();
    const user = userEvent.setup();

    render(<Launch />);
    await screen.findByText("Northlight Machine");
    await user.click(screen.getByRole("checkbox", { name: /quiet-desk/ }));
    await user.click(screen.getByRole("button", { name: "Start" }));

    await waitFor(() => {
      expect(engine.started).toEqual(["northlight-machine"]);
    });

    await user.click(screen.getByRole("button", { name: "Stop" }));
    expect(
      await screen.findByText("A run is in progress — stop it?"),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Stop run" }));

    expect(engine.stopCalls()).toBe(1);
    act(() => {
      ingestOwnedEnded({ exit: null, stopped_by_user: true, stderr_tail: "" });
    });

    await screen.findByText("Stopped — 0 runs recorded");
    await waitFor(() => {
      expect(engine.started).toEqual(["northlight-machine"]);
    });
    expect(screen.getByText("northlight-machine — stopped, recorded nothing")).toBeInTheDocument();
  });
});
