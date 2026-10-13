import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { emit } from "@tauri-apps/api/event";
import { afterEach, describe, expect, it } from "vitest";
import App from "./App";
import type { RunCard } from "./modules/engine/types";
import { launchScenariosFixture } from "./modules/launch/fixtures";
import { go } from "./modules/nav/store";
import { resetLiveRun } from "./modules/runs/live";
import { mockCommands } from "./testing/mock-commands";

function card(overrides: Partial<RunCard> = {}): RunCard {
  return {
    schema: "anymatter.eval.runcard",
    run_id: "own-1",
    scenario: "north",
    owner: "gui",
    started_at_unix_ms: 1_000,
    alive_at_unix_ms: 900_000,
    repeats: 3,
    repeat: 1,
    phase: "ask",
    done: 1,
    total: 10,
    rate_per_sec: 2,
    eta_ms: 5_000,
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

const ownedCard = () => card();
const foreignCard = () =>
  card({ run_id: "ext-1", scenario: "quiet-desk", owner: "terminal" });

afterEach(() => {
  go({ kind: "dashboard" });
  resetLiveRun();
});

describe("RunControl strip", () => {
  it("recovers a live run from the card list on mount", async () => {
    mockCommands((cmd) => {
      if (cmd === "live_run_cards") return [ownedCard()];
      return null;
    });

    render(<App />);

    expect(await screen.findByText("north")).toBeInTheDocument();
    expect(screen.getByText(/ask · 1\/10/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Stop run" })).toBeInTheDocument();
  });

  it("shows the now line beside the counters in the compact strip", async () => {
    mockCommands((cmd) => {
      if (cmd === "live_run_cards") {
        return [
          card({
            phase: "extracting",
            last_email: { sender: "ada@example.com", subject: "kickoff" },
          }),
        ];
      }
      return null;
    });

    render(<App />);

    expect(await screen.findByText("north")).toBeInTheDocument();
    expect(
      screen.getByText("Reading · ada@example.com · kickoff"),
    ).toBeInTheDocument();
  });

  it("keeps the extraction lens out of the now line once filing runs", async () => {
    mockCommands((cmd) => {
      if (cmd === "live_run_cards") {
        return [
          card({
            phase: "filing",
            done: 1,
            total: 5,
            last_email: { sender: "ada@example.com", subject: "kickoff" },
            last_matter: "Meridian Bank Migration",
          }),
        ];
      }
      return null;
    });

    render(<App />);

    expect(await screen.findByText("north")).toBeInTheDocument();
    expect(
      screen.getByText("Filing · Meridian Bank Migration"),
    ).toBeInTheDocument();
    expect(
      screen.queryByText(/Reading · /),
    ).not.toBeInTheDocument();
  });

  it("shows the owned run over a foreign one", async () => {
    mockCommands((cmd) => {
      if (cmd === "live_run_cards") return [foreignCard(), ownedCard()];
      return null;
    });

    render(<App />);

    expect(await screen.findByText("north")).toBeInTheDocument();
    expect(screen.queryByText("quiet-desk")).not.toBeInTheDocument();
    expect(screen.getByText("Owned")).toBeInTheDocument();
    expect(screen.queryByText(/started from/)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Stop run" })).toBeInTheDocument();
  });

  it("shows a foreign run labeled as watched with its owner, without a stop", async () => {
    mockCommands((cmd) => {
      if (cmd === "live_run_cards") return [foreignCard()];
      return null;
    });

    render(<App />);

    expect(await screen.findByText("quiet-desk")).toBeInTheDocument();
    expect(screen.getByText("repeat 1/3 · ask · 1/10")).toBeInTheDocument();
    expect(screen.getByText("Watched")).toBeInTheDocument();
    expect(screen.getByText("terminal")).toBeInTheDocument();
    expect(screen.queryByText(/started from/)).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Stop run" }),
    ).not.toBeInTheDocument();
  });

  it("stays idle when no card is alive", async () => {
    mockCommands((cmd) => {
      if (cmd === "live_run_cards") return [];
      return null;
    });

    render(<App />);

    expect(await screen.findByRole("button", { name: "Start a run" })).toBeInTheDocument();
  });

  it("follows card changes pushed over the live event", async () => {
    mockCommands((cmd) => {
      if (cmd === "live_run_cards") return [];
      return null;
    });

    render(<App />);
    await screen.findByRole("button", { name: "Start a run" });

    await act(async () => {
      await emit("runs://live", { cards: [ownedCard()] });
    });
    expect(await screen.findByText("north")).toBeInTheDocument();
  });

  it("stands down on the Launch page where the full live card renders", async () => {
    mockCommands((cmd, payload): unknown => {
      if (cmd === "live_run_cards") return [ownedCard()];
      if (cmd === "engine_cmd") {
        const { args } = payload as { args: string[] };
        const sub = args[0] ?? "";
        const docs: Record<string, unknown> = {
          scenarios: launchScenariosFixture,
          runs: { schema_version: 1, runs: [], unreadable: [] },
        };
        if (sub in docs) {
          return { exit: 0, stdout: JSON.stringify(docs[sub]), stderr: "" };
        }
        return { exit: 1, stdout: "", stderr: "unused" };
      }
      return null;
    });

    render(<App />);
    await screen.findByText("north");

    fireEvent.click(screen.getByRole("button", { name: "Launch" }));
    expect(await screen.findByText(/running for/)).toBeInTheDocument();

    // Every strip fact would be on screen twice with the card up, so
    // the strip prints nothing there — not even its stop button.
    expect(screen.queryByText("ask · 1/10")).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Stop run" }),
    ).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Stop" })).toBeInTheDocument();
  });
});

describe("owned run end", () => {
  it("shows the idle shortcut again once the owned run's end landed", async () => {
    mockCommands((cmd) => {
      if (cmd === "live_run_cards") return [ownedCard()];
      return null;
    });

    render(<App />);
    expect(await screen.findByText("north")).toBeInTheDocument();

    await act(async () => {
      await emit("runs://owned-ended", {
        exit: 0,
        stopped_by_user: false,
        stderr_tail: "",
      });
      await emit("runs://live", { cards: [] });
    });

    expect(await screen.findByRole("button", { name: "Start a run" })).toBeInTheDocument();
  });
});

describe("close while a run is live", () => {
  it("asks, stops through the backend, and closes once the run ended", async () => {
    const invoked = mockCommands((cmd): unknown => {
      if (cmd === "run_stop") return true;
      if (cmd === "run_status") return false;
      if (cmd === "live_run_cards") return [ownedCard()];
      return null;
    });

    render(<App />);
    await screen.findByText("north");
    await act(async () => {
      await emit("close-requested-while-running");
    });
    expect(
      await screen.findByText("A run is in progress — stop it?"),
    ).toBeInTheDocument();

    fireEvent.click(screen.getByText("Stop and close"));
    await waitFor(() => {
      expect(invoked).toContain("run_stop");
    });

    // The engine's process ends: the terminal outcome lands and the
    // card disappears; only then may the pending close poll the
    // backend and go through.
    await act(async () => {
      await emit("runs://owned-ended", {
        exit: null,
        stopped_by_user: true,
        stderr_tail: "",
      });
      await emit("runs://live", { cards: [] });
    });

    await waitFor(() => {
      expect(invoked).toContain("run_status");
    });
    await waitFor(() => {
      expect(invoked).toContain("plugin:window|close");
    });
  });

  it("a foreign run alone never blocks the pending close", async () => {
    const invoked = mockCommands((cmd): unknown => {
      if (cmd === "run_stop") return true;
      if (cmd === "run_status") return false;
      if (cmd === "live_run_cards") return [foreignCard(), ownedCard()];
      return null;
    });

    render(<App />);
    await screen.findByText("north");
    await act(async () => {
      await emit("close-requested-while-running");
    });
    fireEvent.click(await screen.findByText("Stop and close"));

    // The GUI's own run ends while the foreign card is still alive —
    // only the owned run ever gated the close, so it must go through.
    await act(async () => {
      await emit("runs://owned-ended", {
        exit: null,
        stopped_by_user: true,
        stderr_tail: "",
      });
      await emit("runs://live", { cards: [foreignCard()] });
    });

    await waitFor(() => {
      expect(invoked).toContain("run_status");
    });
    await waitFor(() => {
      expect(invoked).toContain("plugin:window|close");
    });
  });

  it("cancelling keeps the window open and the run untouched", async () => {
    const invoked = mockCommands((cmd) => {
      if (cmd === "live_run_cards") return [ownedCard()];
      return null;
    });

    render(<App />);
    await screen.findByText("north");
    await act(async () => {
      await emit("close-requested-while-running");
    });
    fireEvent.click(await screen.findByText("Keep running"));

    await waitFor(() => {
      expect(
        screen.queryByText("A run is in progress — stop it?"),
      ).not.toBeInTheDocument();
    });
    expect(invoked).not.toContain("run_stop");
  });

  it("a busy backend answer blocks the pending close", async () => {
    const invoked = mockCommands((cmd): unknown => {
      if (cmd === "run_stop") return true;
      if (cmd === "run_status") return true;
      if (cmd === "live_run_cards") return [ownedCard()];
      return null;
    });

    render(<App />);
    await screen.findByText("north");
    await act(async () => {
      await emit("close-requested-while-running");
    });
    fireEvent.click(await screen.findByText("Stop and close"));

    await act(async () => {
      await emit("runs://owned-ended", {
        exit: null,
        stopped_by_user: true,
        stderr_tail: "",
      });
      await emit("runs://live", { cards: [] });
    });

    // The backend still reports a live run: the window must stay open.
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(invoked).toContain("run_status");
    expect(invoked).not.toContain("plugin:window|close");
  });
});

describe("stop failures", () => {
  // The mock returns different shapes per command, so the handler
  // declares `unknown` rather than mixing inferred return types.
  const stopFailureCommands = (cmd: string): unknown => {
    if (cmd === "live_run_cards") return [ownedCard()];
    if (cmd === "run_stop") return false;
    return null;
  };
  const stopErrorCommands = (cmd: string): unknown => {
    if (cmd === "live_run_cards") return [ownedCard()];
    if (cmd === "run_stop") return Promise.reject(new Error("backend gone"));
    return null;
  };

  it("surfaces a transient failure when the backend has nothing to stop", async () => {
    mockCommands(stopFailureCommands);

    render(<App />);
    await screen.findByText("north");

    fireEvent.click(screen.getByRole("button", { name: "Stop run" }));
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByText("Stop run"));

    expect(
      await screen.findByRole("status"),
    ).toHaveTextContent("Nothing was stopped");
  });

  it("surfaces a transient failure when the stop command errors", async () => {
    mockCommands(stopErrorCommands);

    render(<App />);
    await screen.findByText("north");

    fireEvent.click(screen.getByRole("button", { name: "Stop run" }));
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByText("Stop run"));

    expect(await screen.findByRole("status")).toHaveTextContent(
      "Stop failed",
    );
  });
});
