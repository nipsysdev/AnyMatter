import { cleanup, render, screen } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, it, vi } from "vitest";
import { $page } from "../nav/store";
import QuestionPage from "./QuestionPage";
import { reportDetailFixture, reportLegacyFixture } from "./fixtures";

// The question page pulls its report through the one-shot engine
// bridge; mockIPC stands in for invoke with the fixture doc.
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

describe("QuestionPage", () => {
  it("renders verdicts, the expected answer, and each repeat's observed answer", async () => {
    mockEngineDocs({ report: reportDetailFixture });
    $page.set({ kind: "question", runId: RUN_ID, qid: "Q10" });

    render(<QuestionPage />);

    expect(await screen.findByText("Q10")).toBeInTheDocument();
    expect(screen.getAllByText("correct")).toHaveLength(2);
    expect(screen.getByText("incorrect")).toBeInTheDocument();
    expect(screen.getByText(/"sources": 2/)).toBeInTheDocument();
    expect(screen.getByText("maybe five, hard to say")).toBeInTheDocument();
    expect(screen.getByText(/Expected refusal: no/)).toBeInTheDocument();
    expect(screen.getByText(/Cause: value-drift/)).toBeInTheDocument();
  });

  it("shows 'no answer' for repeats without an observed answer", async () => {
    mockEngineDocs({ report: reportDetailFixture });
    $page.set({ kind: "question", runId: RUN_ID, qid: "Q11" });

    render(<QuestionPage />);

    expect(await screen.findByText("Q11")).toBeInTheDocument();
    expect(screen.getAllByText("no answer")).toHaveLength(2);
    expect(screen.getByText("no-path")).toBeInTheDocument();
    expect(screen.getByText("It was probably Lyon.")).toBeInTheDocument();
  });

  it("shows 'not recorded' when an older report lacks the detail fields", async () => {
    mockEngineDocs({ report: reportLegacyFixture });
    $page.set({ kind: "question", runId: RUN_ID, qid: "Q20" });

    render(<QuestionPage />);

    expect(await screen.findByText("Q20")).toBeInTheDocument();
    expect(screen.getAllByText(/not recorded/)).toHaveLength(2);
    expect(screen.queryByText(/Expected refusal/)).not.toBeInTheDocument();
  });

  it("says when the question is missing from the report", async () => {
    mockEngineDocs({ report: reportLegacyFixture });
    $page.set({ kind: "question", runId: RUN_ID, qid: "Q99" });

    render(<QuestionPage />);

    expect(await screen.findByText(/Q99 was not found/)).toBeInTheDocument();
  });
});
