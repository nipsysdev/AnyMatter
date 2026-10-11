import { useStore } from "@nanostores/react";
import { useEffect, useState } from "react";
import { Badge } from "@/components/ui/badge";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { readReport } from "../engine/client";
import type { ReportDoc, ReportRunDoc } from "../engine/types";
import { $page, go } from "../nav/store";
import {
  durationLabel,
  isFailing,
  isFlaky,
  scoreLabel,
  whenLabel,
} from "./format";
import { VerdictRuns } from "./VerdictRuns";

type ReportState =
  | { status: "loading" }
  | { status: "ready"; report: ReportDoc }
  | { status: "error"; message: string };

export default function RunDetail() {
  const page = useStore($page);
  const runId = page.kind === "run" ? page.runId : null;
  const [state, setState] = useState<ReportState>({ status: "loading" });
  const [loadedRunId, setLoadedRunId] = useState<string | null>(null);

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

  if (runId === null) return null;
  if (state.status === "loading") {
    return <p className="text-sm text-neutral-500">Loading…</p>;
  }
  if (state.status === "error") {
    return <p className="text-sm text-red-600">{state.message}</p>;
  }

  const { report } = state;
  const skippedNote =
    report.run.repeats_skipped > 0
      ? ` · ${String(report.run.repeats_skipped)} skipped`
      : "";
  // Failures first, stable within each group (Array#sort is stable).
  const ordered = [...report.questions].sort(
    (a, b) =>
      Number(isFailing(b.per_repeat_verdicts)) -
      Number(isFailing(a.per_repeat_verdicts)),
  );

  return (
    <div className="mx-auto flex max-w-5xl flex-col gap-4">
      <Card>
        <CardHeader>
          <CardTitle className="text-base">{report.run.scenario}</CardTitle>
          <p className="text-xs text-neutral-500">
            {`run ${report.run.id} · ${whenLabel(report.run.created)} · inbox ${report.run.world_hash.slice(0, 6)} · ${durationLabel(report.run.duration_ms)} · ${String(report.run.repeats_scored)} repeats scored${skippedNote}`}
          </p>
          <p className="text-xs text-neutral-500" data-testid="provenance-line">
            {provenanceLine(report.run)}
          </p>
        </CardHeader>
        <CardContent className="flex flex-col gap-3">
          <div className="flex flex-col divide-y divide-neutral-200 dark:divide-neutral-800">
            {report.dimensions.map((dimension) => (
              <div
                key={dimension.key}
                className="flex items-baseline justify-between py-1.5"
              >
                <span className="text-sm">{dimension.label}</span>
                <span className="flex items-baseline gap-3">
                  <span className="text-lg font-semibold tabular-nums">
                    {scoreLabel(dimension.score)}
                  </span>
                  <span className="text-xs tabular-nums text-neutral-500">
                    {`spread ${spreadOf(dimension.per_repeat)}`}
                  </span>
                </span>
              </div>
            ))}
          </div>
          <p className="text-xs text-neutral-500">
            {`Coverage: ${String(report.coverage.strict_correct)}/${String(report.coverage.total)} questions answered strictly · ${String(report.coverage.recorded)} recorded (ungraded) · ${String(report.coverage.no_path)} without a path · ${String(report.coverage.no_match_literal)} no-match literals`}
          </p>
          <p className="text-xs text-neutral-500">
            {`Trust: ${String(report.trust.trap_inventions)} trap inventions · ${String(report.trust.missed_refusals)} missed refusals · ${String(report.trust.false_merges)} false merges`}
          </p>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle className="text-sm font-medium">
            {`Questions (${String(report.questions.length)})`}
          </CardTitle>
        </CardHeader>
        <CardContent>
          <div className="flex flex-col divide-y divide-neutral-200 dark:divide-neutral-800">
            {ordered.map((question) => {
              const flip = isFlaky(question.per_repeat_verdicts);
              return (
                <div
                  key={question.qid}
                  data-testid="question-row"
                  className="flex cursor-pointer items-center justify-between gap-3 py-2"
                  onClick={() => {
                    go({ kind: "question", runId, qid: question.qid });
                  }}
                >
                  <span className="w-16 shrink-0 font-mono text-sm tabular-nums">
                    {question.qid}
                  </span>
                  <VerdictRuns verdicts={question.per_repeat_verdicts} />
                  <span className="flex shrink-0 items-center gap-2 text-xs text-neutral-500">
                    {flip && <Badge variant="outline">flip</Badge>}
                    <span className="font-mono">{question.cause}</span>
                  </span>
                </div>
              );
            })}
          </div>
        </CardContent>
      </Card>
    </div>
  );
}

function spreadOf(values: number[]): string {
  if (values.length === 0) return "—";
  return `${scoreLabel(Math.min(...values))}–${scoreLabel(Math.max(...values))}`;
}

/// One compact provenance line: what produced the answers and from
/// which engine build. The engine embeds its dirty flag in the git
/// hash ("<short>[-dirty]"), so the build renders verbatim; records
/// from before the acquisition field decode with "" and skip the via.
function provenanceLine(run: ReportRunDoc): string {
  const via = run.model_acquisition ? ` via ${run.model_acquisition}` : "";
  return `model ${run.model_mode}${via} · engine build ${run.git_hash}`;
}
