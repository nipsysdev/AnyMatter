import { $runsList } from "./list-store";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { $page } from "../nav/store";
import RunsList from "./RunsList";
import { historyRunsFixture, runsListFixture } from "./fixtures";

// The runs list pulls through the one-shot engine bridge; mockIPC
// stands in for invoke with the fixture docs, keyed by subcommand.
function mockEngineDocs(docs: Record<string, unknown>) {
  mockIPC((cmd, args) => {
    if (cmd !== "engine_cmd") return null;
    const subcommand = (args as { args: string[] }).args[0] ?? "";
    if (!(subcommand in docs)) {
      throw new Error(`unexpected engine command: ${subcommand}`);
    }
    return { exit: 0, stdout: JSON.stringify(docs[subcommand]), stderr: "" };
  });
}

// Reset before each test, not after: the shared cleanup runs last, so
// an afterEach reset would fire the still-mounted list's load effect
// through the previous test's mock and leak stale rows forward.
beforeEach(() => {
  $runsList.set({ status: "loading" });
  $page.set({ kind: "dashboard" });
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("RunsList", () => {
  it("renders the runs newest first with badges and duration", async () => {
    mockEngineDocs({ runs: runsListFixture });

    render(<RunsList />);

    const rows = await screen.findAllByTestId("run-row");
    expect(rows).toHaveLength(2);
    expect(rows[0]).toHaveTextContent("2 ok");
    expect(rows[1]).toHaveTextContent("3 ok");
    expect(screen.getByText(/Oct 2/)).toBeInTheDocument();
    expect(screen.getByText("9a8b7c")).toBeInTheDocument();
    expect(screen.getByText("111aaa")).toBeInTheDocument();
    expect(screen.getByText(/1 failed/)).toBeInTheDocument();
    expect(screen.getAllByText("graded")).toHaveLength(1);
    expect(screen.getByText("74 min")).toBeInTheDocument();
    expect(screen.getAllByText("—")).toHaveLength(2);
  });

  it("navigates to the run detail when a row is clicked", async () => {
    mockEngineDocs({ runs: runsListFixture });

    render(<RunsList />);

    const rows = await screen.findAllByTestId("run-row");
    const first = rows[0];
    if (first === undefined) throw new Error("expected at least one run row");
    await userEvent.click(first);
    expect($page.get()).toEqual({
      kind: "run",
      runId: "north-20261002T120000Z-run1",
    });
  });

  it("reveals history twenty rows at a time", async () => {
    mockEngineDocs({ runs: historyRunsFixture(25) });

    render(<RunsList />);

    expect(await screen.findAllByTestId("run-row")).toHaveLength(20);
    await userEvent.click(screen.getByRole("button", { name: "Show more history" }));
    expect(screen.getAllByTestId("run-row")).toHaveLength(25);
    expect(
      screen.queryByRole("button", { name: "Show more history" }),
    ).not.toBeInTheDocument();
  });

  it("shows the empty state before the first run", async () => {
    mockEngineDocs({ runs: { schema_version: 1, runs: [], unreadable: [] } });

    render(<RunsList />);

    expect(await screen.findByText("No runs yet")).toBeInTheDocument();
  });

  it("surfaces engine failures as the error state", async () => {
    mockIPC((cmd) => {
      if (cmd === "engine_cmd") {
        return { exit: 1, stdout: "", stderr: "error: runs dir missing" };
      }
      return null;
    });

    render(<RunsList />);

    expect(await screen.findByText(/runs dir missing/)).toBeInTheDocument();
  });
});
