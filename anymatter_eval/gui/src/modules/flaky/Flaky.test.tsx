import { render, screen } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  flakyReportR1,
  flakyReportR2,
  flakyReportR3,
  flakyRunsFixture,
} from "./fixtures";
import { $flaky } from "./store";
import Flaky from "./Flaky";

function mockReports(options: { failingRuns?: string[] } = {}) {
  const reports: Record<string, unknown> = {
    "north-r1": flakyReportR1,
    "north-r2": flakyReportR2,
    "north-r3": flakyReportR3,
  };
  mockIPC((cmd, args) => {
    if (cmd !== "engine_cmd") return null;
    const argv = (args as { args: string[] }).args;
    const subcommand = argv[0] ?? "";
    if (subcommand === "runs") {
      return { exit: 0, stdout: JSON.stringify(flakyRunsFixture), stderr: "" };
    }
    if (subcommand === "report") {
      // Plain pulls only — the flaky view never asks for --questions-detail.
      if (argv.length !== 2) {
        return { exit: 1, stdout: "", stderr: "unexpected report arguments" };
      }
      const runId = argv[1];
      if (runId === undefined) {
        throw new Error("report command missing its run id");
      }
      if (options.failingRuns?.includes(runId)) {
        return { exit: 1, stdout: "", stderr: "error: report missing" };
      }
      const doc = reports[runId];
      if (!doc) throw new Error(`no report fixture for ${runId}`);
      return { exit: 0, stdout: JSON.stringify(doc), stderr: "" };
    }
    throw new Error(`unexpected engine command: ${subcommand}`);
  });
}

beforeEach(() => {
  $flaky.set({ status: "loading" });
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("Flaky", () => {
  it("classifies flaky, moved, and stable questions with flaky sorted first", async () => {
    mockReports();

    render(<Flaky />);

    expect(await screen.findByText("Real or luck")).toBeInTheDocument();
    expect(
      screen.getByText(
        "verdict flips between the three passes of one run read as luck; changes that hold across runs read as real",
      ),
    ).toBeInTheDocument();

    const qids = ["Q02", "Q03", "Q01", "Q04"];
    const rendered = screen.getAllByTestId("q-id").map((cell) => cell.textContent);
    expect(rendered).toEqual(qids);

    // Q02 flips inside its newest run: ✓✓✓ · ✓✓✓ · ✓✗✓.
    expect(screen.getByText("✓✓✓ · ✓✓✓ · ✓✗✓")).toBeInTheDocument();
    // Q03 holds within runs but flips majority twice: ✓✓✓ · ✗✗✗ · ✓✓✓.
    expect(screen.getByText("✓✓✓ · ✗✗✗ · ✓✓✓")).toBeInTheDocument();
    expect(screen.getByText("1 within · 0 across")).toBeInTheDocument();
    expect(screen.getByText("0 within · 2 across")).toBeInTheDocument();
    // Q01 and Q04 are both fully stable.
    expect(screen.getAllByText("0 within · 0 across")).toHaveLength(2);

    expect(screen.getByText("flaky")).toBeInTheDocument();
    expect(screen.getByText("moved")).toBeInTheDocument();
    // Q01 and Q04 both read stable.
    expect(screen.getAllByText("stable")).toHaveLength(2);
  });

  it("skips runs whose reports fail to load and says how many", async () => {
    mockReports({ failingRuns: ["north-r1"] });

    render(<Flaky />);

    expect(await screen.findByText("1 run skipped")).toBeInTheDocument();
    // Q04 only existed in the skipped run.
    expect(screen.queryByText("Q04")).not.toBeInTheDocument();
    // Q03 now reads from r2 (incorrect) vs r3 (correct) only: still moved.
    expect(screen.getByText("moved")).toBeInTheDocument();
    expect(screen.getByText("✗✗✗ · ✓✓✓")).toBeInTheDocument();
  });

  it("shows the empty state when there are no graded runs", async () => {
    mockIPC((cmd, args) => {
      if (cmd !== "engine_cmd") return null;
      const subcommand = (args as { args: string[] }).args[0] ?? "";
      if (subcommand === "runs") {
        return {
          exit: 0,
          stdout: JSON.stringify({ schema_version: 1, runs: [], unreadable: [] }),
          stderr: "",
        };
      }
      throw new Error(`unexpected engine command: ${subcommand}`);
    });

    render(<Flaky />);

    expect(await screen.findByText("No graded runs yet")).toBeInTheDocument();
  });
});
