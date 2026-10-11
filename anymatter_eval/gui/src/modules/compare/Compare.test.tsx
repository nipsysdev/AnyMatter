import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  compareDocFixture,
  compareDocHonestFixture,
  compareRunsFixture,
} from "./fixtures";
import { $compareRuns } from "./store";
import Compare from "./Compare";

function mockEngineDocs(docs: Record<string, unknown>) {
  const compareCalls: string[][] = [];
  mockIPC((cmd, args) => {
    if (cmd !== "engine_cmd") return null;
    const argv = (args as { args: string[] }).args;
    const [subcommand, runA, runB] = argv;
    if (subcommand === "compare") {
      if (runA === undefined || runB === undefined) {
        return { exit: 1, stdout: "", stderr: "compare requires two run ids" };
      }
      compareCalls.push(argv.slice(1));
      const doc = docs[`${runA}>${runB}`];
      if (!doc) {
        return {
          exit: 1,
          stdout: "",
          stderr: `no compare fixture for ${runA}>${runB}`,
        };
      }
      return { exit: 0, stdout: JSON.stringify(doc), stderr: "" };
    }
    if (subcommand === undefined || !(subcommand in docs)) {
      throw new Error(`unexpected engine command: ${String(subcommand)}`);
    }
    return { exit: 0, stdout: JSON.stringify(docs[subcommand]), stderr: "" };
  });
  return { compareCalls };
}

beforeEach(() => {
  $compareRuns.set({ status: "loading" });
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("Compare", () => {
  it("defaults to the two newest runs, warns on vintage mismatch, and groups improved before regressed", async () => {
    const user = userEvent.setup();
    mockEngineDocs({
      runs: compareRunsFixture,
      "north-run-b>north-run-a": compareDocFixture,
    });

    render(<Compare />);

    // not_honest: numbers stay visible, but the banner says so and
    // names the two sides' inbox stamps.
    expect(
      await screen.findByText(
        "Different inbox versions (111aaa → 9a8b7c) — this comparison is not honest",
      ),
    ).toBeInTheDocument();

    // Improved first: classification (+0.02), then trust (2 → 1 with
    // lower-is-better, so down is good); ask regressed after.
    const rows = screen.getAllByTestId("dim-row");
    expect(rows).toHaveLength(3);
    expect(rows[0]?.textContent).toContain("Email Classification");
    expect(rows[1]?.textContent).toContain("Never invents");
    expect(rows[1]?.textContent).toContain("↑ -1");
    expect(rows[2]?.textContent).toContain("Ask Answers");

    // Unchanged collapses behind a toggle.
    expect(screen.queryByText("Thread Grouping")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Show 1 unchanged" }));
    expect(screen.getByText("Thread Grouping")).toBeInTheDocument();
    expect(screen.getByText("Unchanged")).toBeInTheDocument();
    expect(screen.getAllByTestId("dim-row")).toHaveLength(4);

    // Flips highlighted on both sides, per repeat slot:
    // Q02 flips 3 × 2 cells, Q05 flips 1 × 2 cells.
    expect(screen.getAllByTestId("verdict-flip")).toHaveLength(8);
  });

  it("drops the honesty warning for matching vintages", async () => {
    mockEngineDocs({
      runs: compareRunsFixture,
      "north-run-b>north-run-a": compareDocHonestFixture,
    });

    render(<Compare />);

    expect(await screen.findByText("Improved")).toBeInTheDocument();
    expect(
      screen.queryByText(/this comparison is not honest/),
    ).not.toBeInTheDocument();
  });

  it("keeps the honesty warning generic when both runs share a stamp", async () => {
    mockEngineDocs({
      runs: compareRunsFixture,
      "north-run-b>north-run-a": {
        ...compareDocFixture,
        vintages: {
          a: { run_id: "north-run-a", world_hash: "111aaa", manifest_sha256: "a".repeat(64) },
          b: { run_id: "north-run-b", world_hash: "111aaa", manifest_sha256: "b".repeat(64) },
        },
      },
    });

    render(<Compare />);

    // Same inbox on both sides: the mismatch is against the current
    // manifest, which the doc cannot quote — so no stamps.
    expect(
      await screen.findByText(
        "Different inbox versions — this comparison is not honest",
      ),
    ).toBeInTheDocument();
  });

  it("shows the empty state when fewer than two graded runs exist", async () => {
    mockEngineDocs({
      runs: {
        schema_version: 1,
        runs: [compareRunsFixture.runs[0]],
        unreadable: [],
      },
    });

    render(<Compare />);

    expect(
      await screen.findByText("Pick two runs to compare (needs at least two)"),
    ).toBeInTheDocument();
  });

  it("reloads the comparison when a picker changes", async () => {
    const user = userEvent.setup();
    const engine = mockEngineDocs({
      runs: compareRunsFixture,
      "north-run-b>north-run-a": compareDocHonestFixture,
      "north-run-b>north-run-old": compareDocHonestFixture,
    });

    render(<Compare />);
    await screen.findByText("Improved");
    await waitFor(() => {
      expect(engine.compareCalls).toEqual([["north-run-b", "north-run-a"]]);
    });

    await user.click(screen.getByRole("combobox", { name: "Run B" }));
    await user.click(
      screen.getByRole("option", { name: /northlight-machine · Sep 20/ }),
    );

    await waitFor(() => {
      expect(engine.compareCalls).toEqual([
        ["north-run-b", "north-run-a"],
        ["north-run-b", "north-run-old"],
      ]);
    });
  });
});
