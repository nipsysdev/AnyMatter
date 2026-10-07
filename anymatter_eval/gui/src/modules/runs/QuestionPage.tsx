import { useStore } from "@nanostores/react";
import { useEffect, useState } from "react";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { readReport } from "../engine/client";
import type { ReportDoc } from "../engine/types";
import { $page } from "../nav/store";
import { VerdictRuns } from "./VerdictRuns";

type ReportState =
  | { status: "loading" }
  | { status: "ready"; report: ReportDoc }
  | { status: "error"; message: string };

export default function QuestionPage() {
  const page = useStore($page);
  const active = page.kind === "question" ? page : null;
  const runId = active?.runId ?? null;
  const [state, setState] = useState<ReportState>({ status: "loading" });
  const [loadedRunId, setLoadedRunId] = useState<string | null>(null);

  // BEHAVIOR: on a run→run navigation the Loading state now lands in
  // the same render as the new run id, instead of one post-paint
  // effect later — the old code could briefly paint the previous
  // run's report before switching to Loading.
  // A new run must show Loading right away, before the effect below
  // refetches — resetting derived state during render (guarded by the
  // previously-loaded id) is the React-endorsed shape for this.
  if (runId !== null && loadedRunId !== runId) {
    setLoadedRunId(runId);
    setState({ status: "loading" });
  }

  useEffect(() => {
    if (runId === null) return;
    let cancelled = false;
    readReport(runId, true)
      .then((report) => {
        if (!cancelled) setState({ status: "ready", report });
      })
      .catch((error: unknown) => {
        if (!cancelled) {
          setState({
            status: "error",
            message: error instanceof Error ? error.message : String(error),
          });
        }
      });
    return () => {
      cancelled = true;
    };
  }, [runId]);

  if (active === null) return null;
  if (state.status === "loading") {
    return <p className="text-sm text-neutral-500">Loading…</p>;
  }
  if (state.status === "error") {
    return <p className="text-sm text-red-600">{state.message}</p>;
  }

  const question = state.report.questions.find((q) => q.qid === active.qid);
  if (!question) {
    return (
      <p className="text-sm text-neutral-500">
        {`Question ${active.qid} was not found in this run's report.`}
      </p>
    );
  }

  return (
    <Card className="mx-auto max-w-3xl">
      <CardHeader>
        <CardTitle className="font-mono text-base tabular-nums">{question.qid}</CardTitle>
        <VerdictRuns verdicts={question.per_repeat_verdicts} />
        <p className="text-xs text-neutral-500">{`Cause: ${question.cause}`}</p>
      </CardHeader>
      <CardContent className="flex flex-col gap-5">
        <section className="flex flex-col gap-2">
          <h2 className="text-xs font-medium text-neutral-500">Expected answer</h2>
          {question.expected_answer === undefined ? (
            <p className="text-sm text-neutral-500">not recorded</p>
          ) : (
            <pre className="overflow-x-auto rounded-md bg-neutral-100 p-3 font-mono text-xs dark:bg-neutral-900">
              {prettyExpected(question.expected_answer)}
            </pre>
          )}
          {question.expected_refusal !== undefined && (
            <p className="text-xs text-neutral-500">
              {`Expected refusal: ${question.expected_refusal ? "yes" : "no"}`}
            </p>
          )}
        </section>
        <section className="flex flex-col gap-2">
          <h2 className="text-xs font-medium text-neutral-500">Observed answers</h2>
          {question.per_repeat_answers === undefined ? (
            <p className="text-sm text-neutral-500">not recorded</p>
          ) : (
            <div className="flex flex-col divide-y divide-neutral-200 dark:divide-neutral-800">
              {question.per_repeat_answers.map((answer, index) => (
                <div key={index} className="flex gap-3 py-1.5">
                  <span className="w-20 shrink-0 text-xs tabular-nums text-neutral-500">
                    {`Repeat ${String(index + 1)}`}
                  </span>
                  {answer === null ? (
                    <span className="text-sm text-neutral-500">no answer</span>
                  ) : (
                    <span className="text-sm break-words whitespace-pre-wrap">{answer}</span>
                  )}
                </div>
              ))}
            </div>
          )}
        </section>
      </CardContent>
    </Card>
  );
}

function prettyExpected(expected: string): string {
  try {
    return JSON.stringify(JSON.parse(expected) as unknown, null, 2);
  } catch {
    return expected;
  }
}
