import { useStore } from "@nanostores/react";
import { atom } from "nanostores";
import { useEffect } from "react";
import {
  Line,
  LineChart,
  ReferenceLine,
  ResponsiveContainer,
  XAxis,
  YAxis,
} from "recharts";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import {
  ChartContainer,
  ChartLegend,
  ChartLegendContent,
  ChartTooltip,
  ChartTooltipContent,
  type ChartConfig,
} from "@/components/ui/chart";
import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyTitle,
} from "@/components/ui/empty";
import { DIMENSION_KEYS } from "../engine/types";
import { go } from "../nav/store";
import { dimensionColor } from "./colors";
import {
  gateHeadline,
  gateOf,
  windowScoresFor,
  type GateEntry,
} from "./gates";
import { loadDashboard, $dashboard } from "./store";
import {
  markerLabel,
  movementsOf,
  spanLabel,
  verdictSentence,
  vintageMarkers,
} from "./arrows";
import type { MovementWord } from "./arrows";

// Click a card → that capability's trend line lights up, the rest
// gray out. Null means the calm default: all lines muted.
export const $highlight = atom<string | null>(null);

export default function Dashboard() {
  const state = useStore($dashboard);
  const highlight = useStore($highlight);

  useEffect(() => {
    if (state.status === "loading") void loadDashboard();
  }, [state.status]);

  if (state.status === "loading") {
    return <p className="text-sm text-neutral-500">Loading…</p>;
  }
  if (state.status === "error") {
    return <p className="text-sm text-red-600">{state.message}</p>;
  }
  if (state.status === "empty") {
    const recorded = state.recordedCount ?? 0;
    return (
      <Empty className="mx-auto max-w-md py-16">
        <EmptyHeader>
          <EmptyTitle>
            {recorded > 0
              ? `No graded runs yet (${String(recorded)} recorded)`
              : "No runs yet"}
          </EmptyTitle>
          <EmptyDescription>
            {recorded > 0
              ? "Runs exist but none produced a score card yet."
              : "Run the eval once to see capability scores."}
          </EmptyDescription>
        </EmptyHeader>
        <EmptyContent>
          <Button onClick={() => { go({ kind: "launch" }); }}>Run your first eval</Button>
        </EmptyContent>
      </Empty>
    );
  }

  const { report, trend, runs } = state;
  const newest = runs.runs.find((run) => run.graded) ?? runs.runs[0];
  // The ready state always carries a graded run; this guard only
  // satisfies the compiler for an impossible empty-run doc.
  if (!newest) return null;
  const movements = movementsOf(trend.points, DIMENSION_KEYS);
  const movementByKey = new Map(movements.map((m) => [m.key, m]));
  const verdict = verdictSentence(
    report.dimensions.map((dimension) => ({
      label: dimension.label,
      word: movementByKey.get(dimension.key)?.word ?? null,
    })),
  );
  const markers = vintageMarkers(trend.points);
  const chartRows = trend.points.map((point, index) => ({ i: index, ...point.scores }));
  const someHistory = trend.points.length > 1;
  const gateByKey = new Map(
    report.dimensions.map((dimension) => {
      const { latest, window } = windowScoresFor(trend.points, dimension.key);
      return [dimension.key, gateOf(dimension.key, latest, window)];
    }),
  );
  const gateEntries: GateEntry[] = report.dimensions.map((dimension) => ({
    key: dimension.key,
    label: dimension.label,
    result: gateByKey.get(dimension.key) ?? { state: "not-yet", margin: null },
  }));
  const headline = gateHeadline(gateEntries);
  const chartConfig = Object.fromEntries(
    report.dimensions.map((dimension) => [
      dimension.key,
      { label: dimension.label, color: dimensionColor(dimension.key) },
    ]),
  ) as ChartConfig;

  return (
    <div className="mx-auto flex max-w-5xl flex-col gap-4">
      <header className="flex flex-col gap-0.5">
        <h1 className="text-lg font-semibold">{headline}</h1>
        <p className="text-sm text-neutral-600 dark:text-neutral-300">
          {verdict ?? "Overall: trends appear after a few runs"}
        </p>
        <p className="text-xs text-neutral-500">
          {newest.scenario} · inbox {newest.world_hash.slice(0, 6)} ·{" "}
          {shortWhen(newest.created)} · {newest.repeats_ok}{" "}
          {newest.repeats_ok === 1 ? "pass" : "passes"} · {spanLabel(trend)}
        </p>
      </header>

      <div className="grid grid-cols-2 gap-3 md:grid-cols-4">
        {report.dimensions.map((dimension) => {
          const movement = movementByKey.get(dimension.key);
          const highlighted = highlight === dimension.key;
          return (
            <Card
              key={dimension.key}
              className={highlighted ? "ring-2 ring-blue-500" : "cursor-pointer"}
              onClick={() => { $highlight.set(highlighted ? null : dimension.key); }}
            >
              <CardHeader>
                <CardTitle className="text-sm font-medium">{dimension.label}</CardTitle>
              </CardHeader>
              <CardContent>
                <div className="flex items-baseline gap-2">
                  <span className="text-3xl font-semibold tabular-nums">
                    {formatScore(dimension.score)}
                  </span>
                  {someHistory && movement?.word && (
                    <span className={movementToneClass(movement.word)}>
                      {arrowOf(movement.word)} {movement.word}
                    </span>
                  )}
                </div>
                <GateChip
                  result={gateByKey.get(dimension.key)}
                  isCount={dimension.key === "trust"}
                />
                {hasSpread(dimension.per_repeat) && (
                  <p className="mt-1 text-xs text-neutral-500">
                    spread {formatScore(minOf(dimension.per_repeat))}–
                    {formatScore(maxOf(dimension.per_repeat))}
                  </p>
                )}
                <Sparkline
                  values={trend.points
                    .map((point) => point.scores[dimension.key])
                    .filter((score): score is number => typeof score === "number")}
                  color={dimensionColor(dimension.key)}
                  muted={highlight !== null && !highlighted}
                />
              </CardContent>
            </Card>
          );
        })}
      </div>

      <Card>
        <CardHeader>
          <CardTitle className="text-sm font-medium">Capability trend</CardTitle>
        </CardHeader>
        <CardContent>
          <ChartContainer config={chartConfig} className="h-[280px] w-full">
            <LineChart data={chartRows} margin={{ top: 8, right: 16, bottom: 0, left: 0 }}>
              {/* Runs are the x progression — one dot per run in order;
                  dates live in the span line and the hover. Padding
                  keeps the outermost runs off the plot edges. */}
              <XAxis
                dataKey="i"
                padding={{ left: 28, right: 28 }}
                tickFormatter={(index: number) => String(index + 1)}
              />
              <YAxis
                yAxisId="left"
                width={36}
                domain={[0, 1]}
                tickFormatter={(value: number) => value.toFixed(2)}
              />
              <ChartTooltip
                content={
                  <ChartTooltipContent
                    labelFormatter={(label: unknown) => {
                      const index = Number(label);
                      const point = trend.points[index];
                      return point ? `run ${String(index + 1)} · ${shortWhen(point.created)}` : "";
                    }}
                    formatter={(value: unknown) =>
                      typeof value === "number" ? value.toFixed(2) : String(value)
                    }
                    hideIndicator
                  />
                }
              />
              {markers.map((marker) => (
                <ReferenceLine
                  key={marker.atIndex}
                  x={marker.atIndex}
                  yAxisId="left"
                  stroke="#a3a3a3"
                  strokeDasharray="4 4"
                  label={
                    markers.length <= 6
                      ? {
                          value: markerLabel(marker),
                          position: "top",
                          fontSize: 10,
                        }
                      : undefined
                  }
                />
              ))}
              {report.dimensions.map((dimension) => {
                // Every capability draws in its own color; clicking a
                // card keeps its line bold and fades the others so one
                // story stands out. The violation count shares this
                // 0–1 ruler: it rides the floor at zero, and a spike
                // runs off the top on purpose — the card carries the
                // exact number.
                const highlighted = highlight === dimension.key;
                const dimmed = highlight !== null && !highlighted;
                return (
                  <Line
                    key={dimension.key}
                    type="monotone"
                    dataKey={dimension.key}
                    yAxisId="left"
                    dot={{ r: highlighted ? 3.5 : 2.5 }}
                    strokeWidth={highlighted ? 3 : 2}
                    stroke={dimensionColor(dimension.key)}
                    strokeOpacity={dimmed ? 0.25 : 1}
                  />
                );
              })}
              <ChartLegend content={<ChartLegendContent />} />
            </LineChart>
          </ChartContainer>
        </CardContent>
      </Card>

      <p className="text-xs text-neutral-500">
        Coverage: {report.coverage.strict_correct}/{report.coverage.total} questions
        answered strictly · {report.coverage.recorded} recorded (ungraded) ·{" "}
        {report.coverage.no_path} without a path ·{" "}
        {report.coverage.no_match_literal} no-match literals
      </p>
    </div>
  );
}

function Sparkline({
  values,
  color,
  muted,
}: {
  readonly values: number[];
  readonly color: string;
  readonly muted: boolean;
}) {
  if (values.length < 2) return null;
  return (
    <ResponsiveContainer width="100%" height={28}>
      <LineChart data={values.map((value, index) => ({ i: index, value }))}>
        <Line
          type="monotone"
          dataKey="value"
          dot={false}
          strokeWidth={muted ? 1 : 1.5}
          strokeOpacity={muted ? 0.3 : 1}
          stroke={color}
        />
      </LineChart>
    </ResponsiveContainer>
  );
}

function arrowOf(word: string): string {
  // The arrow carries the meaning; color only reinforces.
  if (word === "improving") return "↑";
  if (word === "slipping") return "↓";
  return "→";
}

function movementToneClass(word: MovementWord): string {
  if (word === "improving") return "text-sm text-green-700 dark:text-green-400";
  if (word === "slipping") return "text-sm text-red-700 dark:text-red-400";
  return "text-sm text-neutral-500";
}

function formatScore(score: number): string {
  return Number.isInteger(score) ? String(score) : score.toFixed(2);
}

function GateChip({
  result,
  isCount,
}: {
  readonly result: { state: string; margin: number | null } | undefined;
  readonly isCount: boolean;
}) {
  if (!result) return null;
  if (result.state === "ready") {
    return (
      <p className="mt-1 text-xs font-medium text-green-700 dark:text-green-400">
        {isCount ? "0 violations" : "✓"} prod-ready
      </p>
    );
  }
  if (result.state === "regressed") {
    return (
      <p className="mt-1 text-xs font-medium text-red-700 dark:text-red-400">
        regressed — held the bar earlier
        {result.margin !== null && ` (−${formatScore(result.margin)})`}
      </p>
    );
  }
  return (
    <p className="mt-1 text-xs text-neutral-500">
      not yet
      {result.margin !== null && ` · −${formatScore(result.margin)} to the bar`}
    </p>
  );
}

function hasSpread(values: number[]): boolean {
  return values.length > 1 && minOf(values) !== maxOf(values);
}

function minOf(values: number[]): number {
  return values.length ? Math.min(...values) : 0;
}

function maxOf(values: number[]): number {
  return values.length ? Math.max(...values) : 0;
}

function shortWhen(created: string): string {
  const date = new Date(created);
  if (Number.isNaN(date.getTime())) return created;
  return date.toLocaleDateString("en-CA", { month: "short", day: "numeric" });
}
