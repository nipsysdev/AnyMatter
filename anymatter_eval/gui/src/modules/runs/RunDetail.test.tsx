import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, it, vi } from "vitest";
import { $page } from "../nav/store";
import RunDetail from "./RunDetail";
import { reportDetailFixture } from "./fixtures";

// The run detail pulls its report through the one-shot engine bridge;
// mockIPC stands in for invoke with the fixture doc.
function mockEngineDocs(docs: Record<string, unknown>) {
  mockIPC((cmd, args) => {
    if (cmd !== "engine_cmd") return null;
    const subcommand = (args as { args: string[] }).args[0];
    if (!(subcommand in docs)) {
      throw new Error(`unexpected engine command: ${subcommand}`);
    }
    return { exit: 0, stdout: JSON.stringify(docs[subcommand]), stderr: "" };
  });
}

const RUN_ID = "north-20261002T120000Z-run1";

afterEach(() => {
  cleanup();
  $page.set({ kind: "dashboard" });
  vi.restoreAllMocks();
});

describe("RunDetail", () => {
  it("renders dimension rows, coverage, and the trust counters", async () => {
    mockEngineDocs({ report: reportDetailFixture });
    $page.set({ kind: "run", runId: RUN_ID });

    render(<RunDetail />);

    expect(await screen.findByText("Email Classification")).toBeInTheDocument();
    expect(screen.getByText("Never invents")).toBeInTheDocument();
    expect(screen.getByText(/Coverage: 3\/10 questions/)).toBeInTheDocument();
    expect(
      screen.getByText(/0 trap inventions · 1 missed refusals · 0 false merges/),
    ).toBeInTheDocument();
  });

  it("orders failures before all-correct questions", async () => {
    mockEngineDocs({ report: reportDetailFixture });
    $page.set({ kind: "run", runId: RUN_ID });

    render(<RunDetail />);

    const rows = await screen.findAllByTestId("question-row");
    expect(rows).toHaveLength(3);
    expect(rows[0]).toHaveTextContent("Q10");
    expect(rows[1]).toHaveTextContent("Q11");
    expect(rows[2]).toHaveTextContent("Q01");
    expect(within(rows[2]).getAllByText("correct")).toHaveLength(3);
    expect(within(rows[2]).queryByText("flip")).not.toBeInTheDocument();
  });

  it("marks questions whose verdicts differ between repeats", async () => {
    mockEngineDocs({ report: reportDetailFixture });
    $page.set({ kind: "run", runId: RUN_ID });

    render(<RunDetail />);

    expect((await screen.findAllByText("flip")).length).toBe(2);
  });

  it("navigates to the question page when a row is clicked", async () => {
    mockEngineDocs({ report: reportDetailFixture });
    $page.set({ kind: "run", runId: RUN_ID });

    render(<RunDetail />);

    const rows = await screen.findAllByTestId("question-row");
    await userEvent.click(rows[0]);
    expect($page.get()).toEqual({ kind: "question", runId: RUN_ID, qid: "Q10" });
  });
});
