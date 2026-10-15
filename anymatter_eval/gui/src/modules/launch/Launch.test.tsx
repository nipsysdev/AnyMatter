import { act, render, screen, waitFor, within } from "@testing-library/react";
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

const foreignCard = (overrides: Partial<RunCard> = {}) =>
  card({ run_id: "ext-1", owner: "terminal", ...overrides });

// The freshest completed ask pair the engine writes once an answer
// lands, verbatim wire shape.
const askLastPair = {
  qid: "Q06",
  question: "When is the Halcyon deadline?",
  answer: "March 2, 2026.",
  value: { kind: "date", date: "2026-03-02", number: null, text: null },
  tool: "calendar",
  lang: "en",
};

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

    expect(screen.getByText("repeat 2 failed")).toBeInTheDocument();
    // The event log is not part of the live card view; only the
    // verdict line names the failed repeat.
    expect(screen.queryByText("generate 40/151")).not.toBeInTheDocument();
    expect(screen.queryByText("repeat 1 failed")).not.toBeInTheDocument();
  });

  it("renders no event log on the live card", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          events: [
            repeatDoneLine(0, "ok"),
            "not json at all",
            JSON.stringify({
              event: "progress",
              schema_version: 1,
              repeat: 0,
              repeats: 3,
              phase: "extracting",
              done: 34,
              total: 149,
              rate_per_sec: 2.1,
            }),
          ],
        }),
      ]);
    });

    expect(
      screen.queryByText("extracting 34/149 · 2/s"),
    ).not.toBeInTheDocument();
    expect(screen.queryByText("repeat 1 ok")).not.toBeInTheDocument();
    expect(screen.queryByText("not json at all")).not.toBeInTheDocument();
  });

  it("shows the extraction detail: last-email header, its facts, the run total, step measures", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          last_email: {
            sender: "ada@example.com",
            subject: "Re: kitchen timeline",
          },
          email_facts: [
            {
              kind: "person",
              subject: "Ada Lovelace",
              predicate: "works_for",
              value: "Meridian Bank",
            },
          ],
          facts_total: 238,
        }),
      ]);
    });

    expect(await screen.findByText("ada@example.com")).toBeInTheDocument();
    expect(screen.getByText("Re: kitchen timeline")).toBeInTheDocument();
    expect(screen.getByText("A")).toBeInTheDocument();
    expect(screen.getByText("Facts")).toBeInTheDocument();
    expect(screen.getByText("238 extracted")).toBeInTheDocument();
    expect(screen.getByText("person")).toBeInTheDocument();
    expect(screen.getByText("Ada Lovelace")).toHaveClass("font-medium");
    expect(screen.getByText("works_for")).toBeInTheDocument();
    expect(screen.getByText("Meridian Bank")).toBeInTheDocument();
    expect(screen.getByText("extracting")).toBeInTheDocument();
    expect(screen.getByText("email")).toBeInTheDocument();
    expect(screen.getByText("41 of 151")).toBeInTheDocument();
    expect(screen.getByText("26%")).toBeInTheDocument();
    expect(screen.getByText("4.5")).toBeInTheDocument();
    expect(screen.getByText("email/s")).toBeInTheDocument();
    expect(screen.getByText("2 min")).toBeInTheDocument();
    expect(screen.getByText("left")).toBeInTheDocument();
  });

  /// An emoji-led sender's avatar shows the emoji whole — a lone
  /// half of the surrogate pair would render as a broken glyph.
  it("uses the whole first character of the sender for the avatar, emoji included", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          last_email: {
            sender: "🦊 fox@example.test",
            subject: "Re: den survey",
          },
          email_facts: [],
        }),
      ]);
    });

    expect(screen.getByText("🦊", { exact: true })).toBeInTheDocument();
  });

  it("swaps the extraction header and facts wholesale when the next email completes", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          last_email: {
            sender: "ada@example.com",
            subject: "Re: kitchen timeline",
          },
          email_facts: [
            {
              kind: "person",
              subject: "Ada Lovelace",
              predicate: "works_for",
              value: "Meridian Bank",
            },
          ],
        }),
      ]);
    });
    expect(await screen.findByText("ada@example.com")).toBeInTheDocument();

    act(() => {
      ingestCards([
        card({
          last_email: {
            sender: "bob@example.com",
            subject: "Budget sign-off",
          },
          email_facts: [
            {
              kind: "money",
              subject: "Budget 2026",
              predicate: "amount",
              value: "$12,000",
            },
          ],
          facts_total: 3,
        }),
      ]);
    });

    expect(await screen.findByText("bob@example.com")).toBeInTheDocument();
    expect(screen.queryByText("ada@example.com")).not.toBeInTheDocument();
    expect(screen.queryByText("Ada Lovelace")).not.toBeInTheDocument();
    expect(screen.getByText("$12,000")).toBeInTheDocument();
    expect(screen.getByText("3 extracted")).toBeInTheDocument();
  });

  it("shows the filing detail: the last matter's header, its emails, the run total", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          phase: "filing",
          done: 1,
          total: 5,
          last_matter: "Meridian Bank Migration",
          matter_emails: ["Northlight kickoff", "Contract renewal"],
          filings_total: 7,
        }),
      ]);
    });

    expect(await screen.findByText("Meridian Bank Migration")).toBeInTheDocument();
    expect(screen.getByText("Filed here")).toBeInTheDocument();
    expect(screen.getByText("7 filed")).toBeInTheDocument();
    // Newest at the bottom, in filing order.
    const rows = screen.getAllByRole("listitem");
    const oldest = rows.find((row) => within(row).queryByText("Northlight kickoff"));
    const newest = rows.find((row) =>
      within(row).queryByText("Contract renewal"),
    );
    expect(oldest).not.toBeNull();
    expect(newest).not.toBeNull();
    expect(
      (oldest as Element).compareDocumentPosition(newest as Element) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it("replaces the filing lens when the pipeline files into a different matter", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          phase: "filing",
          done: 1,
          total: 5,
          last_matter: "Meridian Bank Migration",
          matter_emails: ["Northlight kickoff"],
        }),
      ]);
    });
    expect(
      await screen.findByText("Meridian Bank Migration"),
    ).toBeInTheDocument();

    act(() => {
      ingestCards([
        card({
          phase: "filing",
          done: 2,
          total: 5,
          last_matter: "Halcyon rebrand",
          matter_emails: ["Contract renewal"],
          filings_total: 4,
        }),
      ]);
    });

    expect(await screen.findByText("Halcyon rebrand")).toBeInTheDocument();
    expect(screen.queryByText("Northlight kickoff")).not.toBeInTheDocument();
    expect(screen.getByText("Contract renewal")).toBeInTheDocument();
    expect(screen.getByText("4 filed")).toBeInTheDocument();
  });

  it("stands the filing lens in as an empty state before the first filing lands", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          phase: "filing",
          done: 0,
          total: 5,
          last_matter: null,
          matter_emails: [],
        }),
      ]);
    });

    expect(await screen.findByText(/No emails filed yet/)).toBeInTheDocument();
    expect(screen.getByText("0 filed")).toBeInTheDocument();
  });

  it("wipes the detail area when the phase changes", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          last_email: { sender: "ada@example.com", subject: "kickoff" },
          email_facts: [
            {
              kind: "person",
              subject: "Ada Lovelace",
              predicate: "works_for",
              value: "Meridian Bank",
            },
          ],
          facts_total: 5,
        }),
      ]);
    });

    expect(await screen.findByText("ada@example.com")).toBeInTheDocument();
    expect(screen.queryByText("Meridian Bank Migration")).not.toBeInTheDocument();

    act(() => {
      ingestCards([
        card({
          phase: "filing",
          done: 1,
          total: 5,
          last_email: { sender: "ada@example.com", subject: "kickoff" },
          email_facts: [
            {
              kind: "person",
              subject: "Ada Lovelace",
              predicate: "works_for",
              value: "Meridian Bank",
            },
          ],
          last_matter: "Meridian Bank Migration",
          matter_emails: ["Northlight kickoff"],
          filings_total: 2,
        }),
      ]);
    });

    // Both lenses ride the card; the phase decides which one shows.
    expect(await screen.findByText("Meridian Bank Migration")).toBeInTheDocument();
    expect(screen.getByText("Northlight kickoff")).toBeInTheDocument();
    expect(screen.queryByText("ada@example.com")).not.toBeInTheDocument();
    expect(screen.queryByText("Facts")).not.toBeInTheDocument();

    act(() => {
      ingestCards([
        card({
          phase: "ask",
          done: 2,
          total: 10,
          ask: { qid: "Q07", question: "who approved the transfer?" },
          last_matter: "Meridian Bank Migration",
          matter_emails: ["Northlight kickoff"],
        }),
      ]);
    });
    expect(
      await screen.findByText("who approved the transfer?"),
    ).toBeInTheDocument();
    expect(screen.getByText("asking")).toBeInTheDocument();
    expect(screen.getByText("3 of 10")).toBeInTheDocument();
    expect(screen.queryByText("Filed here")).not.toBeInTheDocument();
    expect(screen.queryByText("Northlight kickoff")).not.toBeInTheDocument();
    expect(screen.queryByText("Facts")).not.toBeInTheDocument();
    expect(screen.queryByText("Ada Lovelace")).not.toBeInTheDocument();
  });

  it("renders the last-answered pair beneath the in-flight question", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          phase: "ask",
          done: 7,
          total: 10,
          ask: { qid: "Q07", question: "who approved the transfer?" },
          ask_last: askLastPair,
        }),
      ]);
    });

    // The in-flight question stays on top; the answered pair sits
    // beneath it.
    const inFlight = await screen.findByText("who approved the transfer?");
    const answered = screen.getByText("When is the Halcyon deadline?");
    expect(
      (inFlight as Element).compareDocumentPosition(answered) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(screen.getByText("March 2, 2026.")).toBeInTheDocument();
    // The value chip reads like the step line's measures: tabular
    // value, muted kind label. The tool badge names the answerer.
    expect(screen.getByText("2026-03-02")).toHaveClass("tabular-nums");
    expect(screen.getByText("date")).toBeInTheDocument();
    expect(screen.getByText("calendar")).toBeInTheDocument();
  });

  it("renders nothing for the pair before the first answer lands", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          phase: "ask",
          done: 2,
          total: 10,
          ask: { qid: "Q07", question: "who approved the transfer?" },
        }),
      ]);
    });

    expect(
      await screen.findByText("who approved the transfer?"),
    ).toBeInTheDocument();
    // The ask step-line is untouched by the absent pair.
    expect(screen.getByText("asking")).toBeInTheDocument();
    expect(screen.getByText("3 of 10")).toBeInTheDocument();
    expect(screen.queryByText("March 2, 2026.")).not.toBeInTheDocument();
    expect(screen.queryByText("calendar")).not.toBeInTheDocument();
  });

  it("swaps the pair only when the next answer lands", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          phase: "ask",
          done: 7,
          total: 10,
          ask: { qid: "Q07", question: "who approved the transfer?" },
          ask_last: askLastPair,
        }),
      ]);
    });
    expect(await screen.findByText("March 2, 2026.")).toBeInTheDocument();

    act(() => {
      ingestCards([
        card({
          phase: "ask",
          done: 8,
          total: 10,
          ask: { qid: "Q07", question: "who approved the transfer?" },
          ask_last: {
            ...askLastPair,
            qid: "Q07",
            question: "Combien de courriels attendent une réponse ?",
            answer: "Quarante-deux.",
            value: { kind: "number", date: null, number: 42, text: null },
            tool: "facts",
            lang: "fr",
          },
        }),
      ]);
    });

    // The FR pair renders as-is and replaces the first wholesale.
    expect(await screen.findByText("Quarante-deux.")).toBeInTheDocument();
    expect(screen.queryByText("March 2, 2026.")).not.toBeInTheDocument();
    expect(screen.queryByText("2026-03-02")).not.toBeInTheDocument();
    expect(screen.queryByText("calendar")).not.toBeInTheDocument();
    expect(screen.getByText("42")).toHaveClass("tabular-nums");
    expect(screen.getByText("facts")).toBeInTheDocument();
  });

  it("renders the value line and skips the answer paragraph on a failed ask's null answer", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          phase: "ask",
          done: 8,
          total: 10,
          ask: { qid: "Q08", question: "who approved the transfer?" },
          ask_last: {
            qid: "Q07",
            question: "When is the Halcyon deadline?",
            answer: null,
            value: { kind: "number", date: null, number: 42, text: null },
            tool: "no_match",
            lang: null,
          },
        }),
      ]);
    });

    const answered = await screen.findByText("When is the Halcyon deadline?");
    // The typed value still renders its measure line, below the
    // answered question, and the tool badge speaks user-facing words
    // instead of the engine's internal fallback label.
    const value = screen.getByText("42");
    expect(value).toHaveClass("tabular-nums");
    expect(screen.getByText("number")).toBeInTheDocument();
    expect(
      answered.compareDocumentPosition(value) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(screen.getByText("no match")).toBeInTheDocument();
    expect(screen.queryByText("no_match")).not.toBeInTheDocument();
    // No empty answer paragraph: the pair carries no blank clamped
    // line beneath the question.
    expect(
      screen.queryByText(
        (_content, element) =>
          element !== null &&
          element.classList.contains("line-clamp-3") &&
          element.textContent === "",
      ),
    ).not.toBeInTheDocument();
  });

  it("renders no answer paragraph for an empty answer either", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          phase: "ask",
          done: 8,
          total: 10,
          ask: { qid: "Q08", question: "who approved the transfer?" },
          ask_last: {
            qid: "Q07",
            question: "When is the Halcyon deadline?",
            answer: "",
            value: { kind: "text", date: null, number: null, text: "none" },
            tool: "form-value",
            lang: null,
          },
        }),
      ]);
    });

    const answered = await screen.findByText("When is the Halcyon deadline?");
    const value = screen.getByText("none");
    expect(value).toHaveClass("tabular-nums");
    expect(screen.getByText("typed value")).toBeInTheDocument();
    expect(
      answered.compareDocumentPosition(value) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(screen.queryByText("form-value")).not.toBeInTheDocument();
    expect(
      screen.queryByText(
        (_content, element) =>
          element !== null &&
          element.classList.contains("line-clamp-3") &&
          element.textContent === "",
      ),
    ).not.toBeInTheDocument();
  });

  it("clamps a hostile-long answer line instead of flooding the card", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    const long = "word ".repeat(2_000).trimEnd();
    act(() => {
      ingestCards([
        card({
          phase: "ask",
          done: 7,
          total: 10,
          ask: { qid: "Q07", question: "who approved the transfer?" },
          ask_last: { ...askLastPair, answer: long, value: null },
        }),
      ]);
    });

    // The reader bounds cap the string before it ever reaches the
    // webview; the line-clamp keeps even a capped answer from
    // flooding the card, and a kind without its payload renders no
    // chip.
    const answer = await screen.findByText(long);
    expect(answer).toHaveClass("line-clamp-3");
    expect(screen.queryByText("date")).not.toBeInTheDocument();
    expect(screen.getByText("calendar")).toBeInTheDocument();
  });

  it("renders the email's facts newest-last and swaps in an empty state when the lens empties", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          email_facts: [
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

    const rows = screen.getAllByRole("listitem");
    const oldest = rows.find((row) => within(row).queryByText("Ada Lovelace"));
    const newest = rows.find((row) => within(row).queryByText("E045"));
    expect(oldest).not.toBeNull();
    expect(newest).not.toBeNull();
    expect(
      (oldest as Element).compareDocumentPosition(newest as Element) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();

    act(() => {
      ingestCards([card({ email_facts: [] })]);
    });
    expect(
      await screen.findByText(/No facts yet/),
    ).toBeInTheDocument();
    expect(screen.queryByText("Meridian Bank")).not.toBeInTheDocument();
  });

  it("never renders the message-id key as a fact subject, so no negative number shows", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    act(() => {
      ingestCards([
        card({
          email_facts: [
            {
              kind: "message_meta",
              subject: "-92",
              predicate: "language",
              value: "en",
            },
            {
              kind: "topic",
              subject: "-171",
              predicate: "topic",
              value: "print proofs",
            },
            {
              kind: "person",
              subject: "Ada Lovelace",
              predicate: "works_for",
              value: "Meridian Bank",
            },
          ],
        }),
      ]);
    });

    // The store's row ids are negative for imported mail; the fact
    // row names kind and finding, never the id.
    expect(screen.queryByText("-92")).not.toBeInTheDocument();
    expect(screen.queryByText("-171")).not.toBeInTheDocument();
    expect(screen.getByText("message_meta")).toBeInTheDocument();
    expect(screen.getByText("language")).toBeInTheDocument();
    expect(screen.getByText("en")).toBeInTheDocument();
    // kind badge and predicate share the word: one row carries both.
    expect(screen.getAllByText("topic")).toHaveLength(2);
    expect(screen.getByText("print proofs")).toBeInTheDocument();
    expect(screen.getByText("Ada Lovelace")).toBeInTheDocument();
  });

  it("orders the header, whole-run bar, step bar, and step line on the card", async () => {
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
    // The header carries position and elapsed time; the step line's
    // phase noun is the one place the step is named.
    expect(
      screen.getByText("repeat 2 of 3 · running for 15min"),
    ).toBeInTheDocument();
    expect(screen.queryByText(/step \d of \d/)).not.toBeInTheDocument();
    expect(screen.queryByText(/whole run/)).not.toBeInTheDocument();
    // The step line counts the in-flight question; the asking phase
    // carries no percent, rate, or eta.
    expect(screen.getByText("asking")).toBeInTheDocument();
    expect(screen.getByText("question")).toBeInTheDocument();
    expect(screen.getByText("3 of 10")).toBeInTheDocument();
    expect(screen.queryByText("left")).not.toBeInTheDocument();
  });

  it("renders the header and step line for a single-repeat run mid-pipeline", async () => {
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
    expect(screen.getByText("running for 15min")).toBeInTheDocument();
    expect(
      screen.getByRole("progressbar", { name: "filing phase" }),
    ).toBeInTheDocument();
    expect(screen.getByText("filing")).toBeInTheDocument();
    expect(screen.getByText("2 of 5")).toBeInTheDocument();
    expect(screen.getByText("20%")).toBeInTheDocument();
    expect(screen.getByText("4.5")).toBeInTheDocument();
    expect(screen.getByText("matter/s")).toBeInTheDocument();
  });

  it("shows no step line for a phase outside the step list", async () => {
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
    // is repeat plus elapsed, and no step bar or line renders.
    const whole = await screen.findByRole("progressbar", {
      name: "whole run",
    });
    expect(whole).toHaveAttribute("aria-valuenow", "50");
    expect(
      screen.getByText("repeat 2 of 3 · running for 1h 05min"),
    ).toBeInTheDocument();
    expect(screen.queryByText(/step \d of \d/)).not.toBeInTheDocument();
    expect(screen.queryByText("starting")).not.toBeInTheDocument();
  });

  it("recovers the live run from the card list on mount", async () => {
    const engine = mockEngine([card()]);
    render(<Launch />);
    await act(async () => {
      await refreshLiveCards();
    });

    expect(await screen.findByText(/running for/)).toBeInTheDocument();
    expect(
      screen.getByText("repeat 1 of 3 · running for 15min"),
    ).toBeInTheDocument();
    expect(screen.getByText("Owned")).toBeInTheDocument();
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

  it("shows the owned run card with the step line and no event log", async () => {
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
      screen.getByText("repeat 1 of 3 · running for 15min"),
    ).toBeInTheDocument();
    expect(screen.getByText("extracting")).toBeInTheDocument();
    expect(screen.getByText("41 of 151")).toBeInTheDocument();
    expect(screen.getByText("26%")).toBeInTheDocument();
    expect(
      screen.queryByText("generate 109/151"),
    ).not.toBeInTheDocument();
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
      screen.getByText("repeat 1 of 3 · running for 15min"),
    ).toBeInTheDocument();
    expect(screen.getByText("Watched")).toBeInTheDocument();
    expect(screen.getByText("terminal")).toBeInTheDocument();
    expect(screen.queryByText(/started from/)).not.toBeInTheDocument();
    expect(
      screen.queryByText("generate 102/151"),
    ).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Start" })).toBeDisabled();
    expect(
      screen.queryByRole("button", { name: "Stop" }),
    ).not.toBeInTheDocument();
  });

  it("never announces a ghost card that was already dead at first sight", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    const ghostAt = new Date(1_760_123_456_789);
    const ghost = foreignCard({
      run_id: "ghost-1",
      dead: true,
      alive_at_unix_ms: ghostAt.getTime(),
    });
    act(() => {
      ingestCards([foreignCard(), ghost]);
    });

    // The healthy run finishes cleanly and deletes its own card; the
    // ghost the watcher never saw alive must not step in as its end.
    act(() => {
      ingestCards([ghost]);
    });

    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(screen.queryByText(/ended abruptly/)).not.toBeInTheDocument();
    expect(screen.queryByText(/heartbeats lost/)).not.toBeInTheDocument();
  });

  it("marks a card the watcher saw alive as an abrupt end once nothing is live", async () => {
    mockEngine();
    render(<Launch />);
    await screen.findByText("Northlight Machine");

    const at = new Date(1_760_123_456_789);
    const clock = `${String(at.getHours()).padStart(2, "0")}:${String(at.getMinutes()).padStart(2, "0")}`;
    act(() => {
      ingestCards([foreignCard({ alive_at_unix_ms: at.getTime() })]);
    });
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
      ingestCards([card()]);
    });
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
      ingestCards([card()]);
    });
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
