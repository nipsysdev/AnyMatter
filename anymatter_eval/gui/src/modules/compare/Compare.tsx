import { useStore } from "@nanostores/react";
import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import {
  Empty,
  EmptyDescription,
  EmptyHeader,
  EmptyTitle,
} from "@/components/ui/empty";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { readCompare } from "../engine/client";
import type {
  CompareDimensionDoc,
  CompareDoc,
  RunSummaryDoc,
  RunsDoc,
} from "../engine/types";
import { $compareRuns, loadCompareRuns } from "./store";

type CompareLoad =
  | { status: "idle" }
  | { status: "loading" }
  | { status: "ready"; doc: CompareDoc }
  | { status: "error"; message: string };

type Movement = "improved" | "regressed" | "unchanged";

function movementOf(dimension: CompareDimensionDoc): Movement {
  if (dimension.direction === "flat" || dimension.delta === 0) {
    return "unchanged";
  }
  const down = dimension.delta < 0;
  const good = dimension.lower_is_better ? down : !down;
  return good ? "improved" : "regressed";
}

export default function Compare() {
  const data = useStore($compareRuns);
  const [runA, setRunA] = useState<string | null>(null);
  const [runB, setRunB] = useState<string | null>(null);
  const [defaultsSet, setDefaultsSet] = useState(false);
  const [compare, setCompare] = useState<CompareLoad>({ status: "idle" });
  const [showUnchanged, setShowUnchanged] = useState(false);

  useEffect(() => {
    if (data.status === "loading") void loadCompareRuns();
  }, [data.status]);

  // Default the pickers to the two newest graded runs.
  useEffect(() => {
    if (data.status !== "ready" || defaultsSet) return;
    setDefaultsSet(true);
    const graded = newestGradedRuns(data.runs);
    if (graded[0]) setRunA(graded[0].id);
    if (graded[1]) setRunB(graded[1].id);
  }, [data, defaultsSet]);

  useEffect(() => {
    if (!runA || !runB || runA === runB) return;
    let cancelled = false;
    setCompare({ status: "loading" });
    readCompare(runA, runB)
      .then((doc) => {
        if (!cancelled) setCompare({ status: "ready", doc });
      })
      .catch((error: unknown) => {
        if (!cancelled) {
          setCompare({
            status: "error",
            message: error instanceof Error ? error.message : String(error),
          });
        }
      });
    return () => {
      cancelled = true;
    };
  }, [runA, runB]);

  if (data.status === "loading") {
    return <p className="text-sm text-neutral-500">Loading…</p>;
  }
  if (data.status === "error") {
    return <p className="text-sm text-red-600">{data.message}</p>;
  }

  const graded = newestGradedRuns(data.runs);
  if (graded.length < 2) {
    return (
      <Empty className="mx-auto max-w-md py-16">
        <EmptyHeader>
          <EmptyTitle>Compare runs</EmptyTitle>
          <EmptyDescription>
            Pick two runs to compare (needs at least two)
          </EmptyDescription>
        </EmptyHeader>
      </Empty>
    );
  }

  const items = graded.map((run) => ({ value: run.id, label: runLabel(run) }));

  return (
    <div className="mx-auto flex max-w-5xl flex-col gap-4">
      <Card>
        <CardHeader>
          <CardTitle className="text-sm font-medium">Compare</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-wrap items-center gap-4">
          <Picker label="Run A" value={runA} items={items} onChange={setRunA} />
          <Picker label="Run B" value={runB} items={items} onChange={setRunB} />
          {runA !== null && runA === runB && (
            <p className="text-sm text-neutral-500">Pick two different runs.</p>
          )}
        </CardContent>
      </Card>

      {compare.status === "loading" && (
        <p className="text-sm text-neutral-500">Loading…</p>
      )}
      {compare.status === "error" && (
        <p className="text-sm text-red-600">{compare.message}</p>
      )}
      {compare.status === "ready" && (
        <CompareBody
          doc={compare.doc}
          showUnchanged={showUnchanged}
          onToggleUnchanged={() => setShowUnchanged((value) => !value)}
        />
      )}
    </div>
  );
}

function CompareBody({
  doc,
  showUnchanged,
  onToggleUnchanged,
}: {
  doc: CompareDoc;
  showUnchanged: boolean;
  onToggleUnchanged: () => void;
}) {
  const honestIssue = doc.not_honest ?? doc.vintage_mismatch;
  const improved = doc.dimensions.filter((d) => movementOf(d) === "improved");
  const regressed = doc.dimensions.filter((d) => movementOf(d) === "regressed");
  const unchanged = doc.dimensions.filter((d) => movementOf(d) === "unchanged");

  return (
    <>
      {honestIssue && (
        <div className="rounded-lg bg-amber-100 p-3 text-sm text-amber-900 dark:bg-amber-900/30 dark:text-amber-200">
          Different inbox versions — this comparison is not honest
        </div>
      )}

      <Card>
        <CardHeader>
          <CardTitle className="text-sm font-medium">Dimensions</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-4">
          {improved.length > 0 && <Group title="Improved" rows={improved} />}
          {regressed.length > 0 && <Group title="Regressed" rows={regressed} />}
          {unchanged.length > 0 && (
            <div className="flex flex-col gap-2">
              <Button
                variant="ghost"
                size="sm"
                className="w-fit"
                onClick={onToggleUnchanged}
              >
                {showUnchanged
                  ? "Hide unchanged"
                  : `Show ${unchanged.length} unchanged`}
              </Button>
              {showUnchanged && <Group title="Unchanged" rows={unchanged} />}
            </div>
          )}
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle className="text-sm font-medium">Questions that moved</CardTitle>
        </CardHeader>
        <CardContent>
          {doc.questions_moved.length === 0 ? (
            <p className="text-sm text-neutral-500">
              No questions changed verdicts.
            </p>
          ) : (
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>Question</TableHead>
                  <TableHead>Run A verdicts</TableHead>
                  <TableHead>Run B verdicts</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {doc.questions_moved.map((question) => (
                  <TableRow key={question.qid}>
                    <TableCell className="font-medium">{question.qid}</TableCell>
                    <TableCell>
                      {verdictCell(question.verdicts_a, question.verdicts_b)}
                    </TableCell>
                    <TableCell>
                      {verdictCell(question.verdicts_b, question.verdicts_a)}
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          )}
        </CardContent>
      </Card>
    </>
  );
}

function Group({ title, rows }: { title: string; rows: CompareDimensionDoc[] }) {
  return (
    <section className="flex flex-col gap-1">
      <h3 className="text-xs font-semibold tracking-wide text-neutral-500 uppercase">
        {title}
      </h3>
      {rows.map((dimension) => (
        <DimensionRow key={dimension.key} dimension={dimension} />
      ))}
    </section>
  );
}

function DimensionRow({ dimension }: { dimension: CompareDimensionDoc }) {
  const movement = movementOf(dimension);
  const tone =
    movement === "improved"
      ? "text-green-700 dark:text-green-400"
      : movement === "regressed"
        ? "text-red-700 dark:text-red-400"
        : "text-neutral-500";
  const arrow =
    movement === "improved" ? "↑" : movement === "regressed" ? "↓" : "→";
  return (
    <div
      data-testid="dim-row"
      className="flex items-center justify-between gap-4 border-b border-neutral-100 py-1.5 last:border-b-0 dark:border-neutral-800"
    >
      <span className="text-sm">{dimension.label}</span>
      <span className="flex items-center gap-3 text-sm tabular-nums">
        <span className="text-neutral-500">
          {formatScore(dimension.score_a)} → {formatScore(dimension.score_b)}
        </span>
        <span className={tone}>
          {arrow} {formatDelta(dimension.delta)}
        </span>
      </span>
    </div>
  );
}

function verdictCell(verdicts: string[], other: string[]) {
  return (
    <span className="flex flex-wrap gap-1">
      {verdicts.map((verdict, index) =>
        verdict !== other[index] ? (
          <span
            key={index}
            data-testid="verdict-flip"
            className="rounded bg-amber-100 px-1 text-amber-900 dark:bg-amber-900/40 dark:text-amber-200"
          >
            {verdict}
          </span>
        ) : (
          <span key={index}>{verdict}</span>
        ),
      )}
    </span>
  );
}

function Picker({
  label,
  value,
  items,
  onChange,
}: {
  label: string;
  value: string | null;
  items: { value: string; label: string }[];
  onChange: (value: string) => void;
}) {
  return (
    <div className="flex items-center gap-2">
      <span className="text-sm text-neutral-500">{label}</span>
      <Select
        items={items}
        value={value}
        onValueChange={(next) => {
          if (typeof next === "string") onChange(next);
        }}
      >
        <SelectTrigger aria-label={label} className="w-64">
          <SelectValue placeholder="Pick a run" />
        </SelectTrigger>
        <SelectContent>
          {items.map((item) => (
            <SelectItem key={item.value} value={item.value}>
              {item.label}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </div>
  );
}

function newestGradedRuns(runs: RunsDoc): RunSummaryDoc[] {
  return runs.runs
    .filter((run) => run.graded)
    .sort((a, b) => b.created.localeCompare(a.created));
}

function runLabel(run: RunSummaryDoc): string {
  return `${run.scenario} · ${shortWhen(run.created)} · ${run.id.slice(-6)}`;
}

function shortWhen(created: string): string {
  const date = new Date(created);
  if (Number.isNaN(date.getTime())) return created;
  return date.toLocaleDateString("en-CA", { month: "short", day: "numeric" });
}

function formatScore(score: number): string {
  return Number.isInteger(score) ? String(score) : score.toFixed(2);
}

function formatDelta(delta: number): string {
  const magnitude = formatScore(Math.abs(delta));
  if (delta > 0) return `+${magnitude}`;
  if (delta < 0) return `-${magnitude}`;
  return magnitude;
}
