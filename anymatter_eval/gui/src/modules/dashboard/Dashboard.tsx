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
import { loadDashboard, $dashboard } from "./store";
import { movementsOf, spanLabel, verdictSentence, vintageMarkers } from "./arrows";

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
              ? `No graded runs yet (${recorded} recorded)`
              : "No runs yet"}
          </EmptyTitle>
          <EmptyDescription>
            {recorded > 0
              ? "Runs exist but none produced a score card yet."
              : "Run the eval once to see capability scores."}
          </EmptyDescription>
        </EmptyHeader>
        <EmptyContent>
          <Button onClick={() => go({ kind: "launch" })}>Run your first eval</Button>
        </EmptyContent>
      </Empty>
    );
  }

  const { report, trend, runs } = state;
  const newest = runs.runs.find((run) => run.graded) ?? runs.runs[0];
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
  const chartConfig = Object.fromEntries(
    report.dimensions.map((dimension) => [dimension.key, { label: dimension.label }]),
  ) as ChartConfig;

  return (
    <div className="mx-auto flex max-w-5xl flex-col gap-4">
      <Card>
        <CardHeader className="flex-row items-center justify-between">
          <div>
            <CardTitle className="text-base">
              {verdict ?? "Overall: trends appear after a few runs"}
            </CardTitle>
            <p className="text-xs text-neutral-500">
              {newest.scenario} · inbox {newest.world_hash.slice(0, 6)} ·{" "}
              {shortWhen(newest.created)} · {newest.repeats_ok} passes ·{" "}
              {spanLabel(trend)}
            </p>
          </div>
          <Button onClick={() => go({ kind: "launch" })}>Start</Button>
        </CardHeader>
      </Card>

      <div className="grid grid-cols-2 gap-3 md:grid-cols-4">
        {report.dimensions.map((dimension) => {
          const movement = movementByKey.get(dimension.key);
          const highlighted = highlight === dimension.key;
          return (
            <Card
              key={dimension.key}
              className={highlighted ? "ring-2 ring-blue-500" : "cursor-pointer"}
              onClick={() => $highlight.set(highlighted ? null : dimension.key)}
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
                    <span
                      className={
                        movement.word === "improving"
                          ? "text-sm text-green-700 dark:text-green-400"
                          : movement.word === "slipping"
                            ? "text-sm text-red-700 dark:text-red-400"
                            : "text-sm text-neutral-500"
                      }
                    >
                      {arrowOf(movement.word)} {movement.word}
                    </span>
                  )}
                </div>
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
                tickFormatter={(value: number) => value.toFixed(2)}
              />
              {/* Trust counts on its own scale so 0–1 fractions and
                  small violation counts never squash each other. */}
              <YAxis
                yAxisId="right"
                orientation="right"
                width={28}
                domain={[0, "auto"]}
                tickFormatter={(value: number) => String(Math.round(value))}
              />
              <ChartTooltip
                content={
                  <ChartTooltipContent
                    labelFormatter={(label: unknown) => {
                      const index = Number(label);
                      const point = trend.points[index];
                      return point ? `run ${index + 1} · ${shortWhen(point.created)}` : "";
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
                          value: `inbox ${marker.stamp}`,
                          position: "top",
                          fontSize: 10,
                        }
                      : undefined
                  }
                />
              ))}
              {report.dimensions.map((dimension) => {
                // Default state shows dots only: with few runs the
                // connecting strokes read as gridlines. A card click
                // draws that capability's line and fades the rest.
                const highlighted = highlight === dimension.key;
                return highlighted ? (
                  <Line
                    key={dimension.key}
                    type="monotone"
                    dataKey={dimension.key}
                    yAxisId={dimension.key === "trust" ? "right" : "left"}
                    dot={{ r: 3 }}
                    strokeWidth={2.5}
                    stroke="#2563eb"
                  />
                ) : (
                  <Line
                    key={dimension.key}
                    type="monotone"
                    dataKey={dimension.key}
                    yAxisId={dimension.key === "trust" ? "right" : "left"}
                    dot={{
                      r: highlight === null ? 2.5 : 1.5,
                      fill: highlight === null ? "#737373" : "#d4d4d4",
                      stroke: "transparent",
                    }}
                    strokeWidth={0}
                    stroke="transparent"
                    connectNulls={false}
                  />
                );
              })}
            </LineChart>
          </ChartContainer>
          {highlight === null && (
            <p className="mt-1 text-xs text-neutral-500">
              Each dot is one run's score — click a card to draw that
              capability's line.
            </p>
          )}
        </CardContent>
      </Card>

      <p className="text-xs text-neutral-500">
        Coverage: {report.coverage.strict_correct}/{report.coverage.total} questions
        answered strictly · {report.coverage.prose} prose ·{" "}
        {report.coverage.no_path} without a path ·{" "}
        {report.coverage.no_match_literal} no-match literals
      </p>
    </div>
  );
}

function Sparkline({ values, muted }: { values: number[]; muted: boolean }) {
  if (values.length < 2) return null;
  return (
    <ResponsiveContainer width="100%" height={28}>
      <LineChart data={values.map((value, index) => ({ i: index, value }))}>
        <Line
          type="monotone"
          dataKey="value"
          dot={false}
          strokeWidth={1.5}
          stroke={muted ? "#e5e5e5" : "#737373"}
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

function formatScore(score: number): string {
  return Number.isInteger(score) ? String(score) : score.toFixed(2);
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
