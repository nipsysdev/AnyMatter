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

// The loaded comparison, keyed by the run pair it answers so a
// stale doc can never pose as the answer to the current selection.
type CompareResult =
  | { status: "ready"; runA: string; runB: string; doc: CompareDoc }
  | { status: "error"; runA: string; runB: string; message: string };

type Movement = "improved" | "regressed" | "unchanged";

function movementOf(dimension: CompareDimensionDoc): Movement {
  if (dimension.direction === "flat" || dimension.delta === 0) {
    return "unchanged";
  }
  const down = dimension.delta < 0;
  const good = dimension.lower_is_better ? down : !down;
  return good ? "improved" : "regressed";
}

/// The warning's text names the two sides' inbox stamps so the verdict
/// carries its evidence; when both runs share a stamp the mismatch is
/// against the current manifest, which the doc cannot quote.
function honestBanner(doc: CompareDoc): string {
  const stampA = doc.vintages.a.world_hash.slice(0, 6);
  const stampB = doc.vintages.b.world_hash.slice(0, 6);
  const stamps = stampA === stampB ? "" : ` (${stampA} → ${stampB})`;
  return `Different inbox versions${stamps} — this comparison is not honest`;
}

export default function Compare() {
  const data = useStore($compareRuns);
  const [runA, setRunA] = useState<string | null>(null);
  const [runB, setRunB] = useState<string | null>(null);
  const [result, setResult] = useState<CompareResult | null>(null);
  const [showUnchanged, setShowUnchanged] = useState(false);

  useEffect(() => {
    if (data.status === "loading") void loadCompareRuns();
  }, [data.status]);

  // Pickers default to the two newest graded runs until the user
  // picks; a pick survives anything short of a remount.
  const runs = data.status === "ready" ? data.runs : null;
  const graded = runs === null ? [] : newestGradedRuns(runs);
  const selectedA = runA ?? graded[0]?.id ?? null;
  const selectedB = runB ?? graded[1]?.id ?? null;

  useEffect(() => {
    if (selectedA === null || selectedB === null || selectedA === selectedB) {
      return;
    }
    const a = selectedA;
    const b = selectedB;
    let cancelled = false;
    readCompare(a, b)
      .then((doc) => {
        if (!cancelled) setResult({ status: "ready", runA: a, runB: b, doc });
      })
      .catch((error: unknown) => {
        if (!cancelled) {
          setResult({
            status: "error",
            runA: a,
            runB: b,
            message: error instanceof Error ? error.message : String(error),
          });
        }
      });
    return () => {
      cancelled = true;
    };
  }, [selectedA, selectedB]);

  if (data.status === "loading") {
    return <p className="text-sm text-neutral-500">Loading…</p>;
  }
  if (data.status === "error") {
    return <p className="text-sm text-red-600">{data.message}</p>;
  }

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
  const sameRun = selectedA !== null && selectedA === selectedB;
  const answersSelection =
    result !== null && result.runA === selectedA && result.runB === selectedB;
  // While both pickers sit on one run the previous comparison stays
  // on screen beside the "pick two different runs" nudge.
  const current = answersSelection || sameRun ? result : null;
  const loading =
    current === null &&
    selectedA !== null &&
    selectedB !== null &&
    selectedA !== selectedB;

  return (
    <div className="mx-auto flex max-w-5xl flex-col gap-4">
      <Card>
        <CardHeader>
          <CardTitle className="text-sm font-medium">Compare</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-wrap items-center gap-4">
          <Picker label="Run A" value={selectedA} items={items} onChange={setRunA} />
          <Picker label="Run B" value={selectedB} items={items} onChange={setRunB} />
          {sameRun && (
            <p className="text-sm text-neutral-500">Pick two different runs.</p>
          )}
        </CardContent>
      </Card>

      {loading && <p className="text-sm text-neutral-500">Loading…</p>}
      {current?.status === "error" && (
        <p className="text-sm text-red-600">{current.message}</p>
      )}
      {current?.status === "ready" && (
        <CompareBody
          doc={current.doc}
          showUnchanged={showUnchanged}
          onToggleUnchanged={() => {
            setShowUnchanged((value) => !value);
          }}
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
  readonly doc: CompareDoc;
  readonly showUnchanged: boolean;
  readonly onToggleUnchanged: () => void;
}) {
  const honestIssue = doc.not_honest ?? doc.vintage_mismatch;
  const improved = doc.dimensions.filter((d) => movementOf(d) === "improved");
  const regressed = doc.dimensions.filter((d) => movementOf(d) === "regressed");
  const unchanged = doc.dimensions.filter((d) => movementOf(d) === "unchanged");

  return (
    <>
      {honestIssue && (
        <div className="rounded-lg bg-amber-100 p-3 text-sm text-amber-900 dark:bg-amber-900/30 dark:text-amber-200">
          {honestBanner(doc)}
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
                  : `Show ${String(unchanged.length)} unchanged`}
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

function Group({
  title,
  rows,
}: {
  readonly title: string;
  readonly rows: CompareDimensionDoc[];
}) {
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

function DimensionRow({
  dimension,
}: {
  readonly dimension: CompareDimensionDoc;
}) {
  const movement = movementOf(dimension);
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
        <span className={toneOf(movement)}>
          {arrowOf(movement)} {formatDelta(dimension.delta)}
        </span>
      </span>
    </div>
  );
}

function toneOf(movement: Movement): string {
  if (movement === "improved") return "text-green-700 dark:text-green-400";
  if (movement === "regressed") return "text-red-700 dark:text-red-400";
  return "text-neutral-500";
}

function arrowOf(movement: Movement): string {
  if (movement === "improved") return "↑";
  if (movement === "regressed") return "↓";
  return "→";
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
  readonly label: string;
  readonly value: string | null;
  readonly items: { value: string; label: string }[];
  readonly onChange: (value: string) => void;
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
