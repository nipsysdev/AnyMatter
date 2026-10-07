import { render, screen, waitFor } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { $dashboard } from "./store";
import Dashboard from "./Dashboard";
import { reportFixture, runsFixture, trendFixture } from "./fixtures";

// The dashboard pulls everything through the one-shot engine bridge;
// mockIPC stands in for invoke with the fixture docs.
function mockEngineDocs(docs: Record<string, unknown>) {
  mockIPC((cmd, args) => {
    if (cmd !== "engine_cmd") return null;
    const subcommand = (args as { args: string[] }).args[0];
    if (subcommand === undefined || !(subcommand in docs)) {
      throw new Error(`unexpected engine command: ${String(subcommand)}`);
    }
    return { exit: 0, stdout: JSON.stringify(docs[subcommand]), stderr: "" };
  });
}

beforeEach(() => {
  $dashboard.set({ status: "loading" });
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("Dashboard", () => {
  it("renders the verdict sentence, all seven cards, and the span label", async () => {
    mockEngineDocs({
      runs: runsFixture,
      trend: trendFixture,
      report: reportFixture,
    });

    render(<Dashboard />);

    // Entity extraction moved 0.72 vs a 0.61 prior mean → improving;
    // ask answers 0.30 vs 0.40 → slipping. Sentence names it.
    expect(
      await screen.findByText(/1 slipping: Ask Answers/),
    ).toBeInTheDocument();
    for (const label of reportFixture.dimensions.map((d) => d.label)) {
      expect(screen.getByText(label)).toBeInTheDocument();
    }
    expect(
      await screen.findByText(/last 3 runs on this inbox · Sep 20 → Oct 2/),
    ).toBeInTheDocument();
    // Coverage reads as its own quiet line, never a peer card.
    expect(screen.getByText(/Coverage: 3\/10 questions/)).toBeInTheDocument();
  });

  it("shows the first-run state when no graded runs exist", async () => {
    mockEngineDocs({
      runs: { schema_version: 1, runs: [], unreadable: [] },
    });

    render(<Dashboard />);

    expect(await screen.findByText("No runs yet")).toBeInTheDocument();
    expect(screen.getByText("Run your first eval")).toBeInTheDocument();
  });

  it("surfaces engine failures as the error state", async () => {
    mockIPC((cmd) => {
      if (cmd === "engine_cmd") {
        return { exit: 1, stdout: "", stderr: "error: engine exploded" };
      }
      return null;
    });

    render(<Dashboard />);

    expect(await screen.findByText(/engine exploded/)).toBeInTheDocument();
  });

  it("hides arrows when the window holds a single run", async () => {
    mockEngineDocs({
      runs: runsFixture,
      trend: { ...trendFixture, points: trendFixture.points.slice(-1) },
      report: reportFixture,
    });

    render(<Dashboard />);

    expect(
      await screen.findByText("Overall: trends appear after a few runs"),
    ).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.queryByText(/improving/)).not.toBeInTheDocument();
      expect(screen.queryByText(/slipping/)).not.toBeInTheDocument();
    });
  });
});
