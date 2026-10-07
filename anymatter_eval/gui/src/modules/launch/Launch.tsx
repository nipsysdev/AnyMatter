import { useStore } from "@nanostores/react";
import { atom } from "nanostores";
import { useEffect, useState } from "react";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Empty,
  EmptyDescription,
  EmptyHeader,
  EmptyTitle,
} from "@/components/ui/empty";
import { Progress } from "@/components/ui/progress";
import type {
  RunStreamEvent,
  RunSummaryDoc,
  ScenarioDoc,
} from "../engine/types";
import { go } from "../nav/store";
import { $liveRun, type LiveRunState } from "../runs/live";
import { $launchQueue, queueBusy, startQueue, stopQueue, type QueueDone } from "./queue";
import { $launchData, loadLaunch } from "./store";

type RunningLive = Extract<LiveRunState, { status: "running" }>;
type EndedLive = Extract<LiveRunState, { status: "ended" }>;

/// Presentation telemetry the live states themselves drop: the
/// terminal state loses the record path, and no state carries the
/// wall-clock start of the current repeat (the stream's elapsed
/// fields are phase-scoped, so the whole-run estimate times the
/// repeat from the window side). Derived in a store subscription so
/// the component tree never mutates state or calls impure functions
/// during render.
/// BEHAVIOR: the clock survives Launch remounts — it times each
/// repeat from when the live run actually entered it, so a page
/// visited mid-run reports from the repeat's true start.
interface RepeatClock {
  scenario: string;
  repeat: number;
  startedAt: number;
}

interface RunTelemetry {
  clock: RepeatClock | null;
  recordPath: string | null;
}

let telemetry: RunTelemetry = { clock: null, recordPath: null };
let streakClock: RepeatClock | null = null;

const $runTelemetry = atom<RunTelemetry>(telemetry);

$liveRun.subscribe((live) => {
  if (live.status !== "running") {
    streakClock = null;
    return;
  }
  const clock =
    streakClock !== null &&
    streakClock.scenario === live.scenario &&
    streakClock.repeat === live.repeat
      ? streakClock
      : { scenario: live.scenario, repeat: live.repeat, startedAt: Date.now() };
  streakClock = clock;
  const recordPath = live.recordPath ?? telemetry.recordPath;
  if (clock === telemetry.clock && recordPath === telemetry.recordPath) return;
  telemetry = { clock, recordPath };
  $runTelemetry.set(telemetry);
});

/// Drops the latched record path, keeping only what the current live
/// run still carries — used when a fresh mount must not show a path
/// recorded by a previous visit, and when a new queue starts.
function resetRecordPathLatch() {
  const live = $liveRun.get();
  const recordPath = live.status === "running" ? live.recordPath : null;
  telemetry = { clock: telemetry.clock, recordPath };
  $runTelemetry.set(telemetry);
}

export default function Launch() {
  const data = useStore($launchData);
  const queue = useStore($launchQueue);
  const live = useStore($liveRun);
  const runTelemetry = useStore($runTelemetry);
  const [picked, setPicked] = useState<string[] | null>(null);
  const [stopAsk, setStopAsk] = useState(false);

  // The scenario of the newest graded run is the natural default pick,
  // applied until the user touches the checkboxes.
  const newestRun =
    data.status === "ready"
      ? data.runs.runs.find((run) => run.graded)
      : undefined;
  const selected = picked ?? (newestRun ? [newestRun.scenario] : []);
  const recordPath = runTelemetry.recordPath;

  const liveActive =
    live.status === "starting" ||
    live.status === "running" ||
    live.status === "stopping";

  useEffect(() => {
    if (data.status === "loading") void loadLaunch();
  }, [data.status]);

  // A fresh mount must not show a record path latched by a previous
  // visit; re-latch only what the current live run still carries.
  useEffect(() => {
    resetRecordPathLatch();
  }, []);

  if (data.status === "loading") {
    return <p className="text-sm text-neutral-500">Loading…</p>;
  }
  if (data.status === "error") {
    return <p className="text-sm text-red-600">{data.message}</p>;
  }

  const { scenarios, runs } = data;
  const finished =
    !liveActive && !queueBusy() && queue.remaining.length === 0 && queue.done.length > 0;
  const recordedCount = queue.done.filter(
    (entry) => !entry.stoppedByUser && entry.exit === 0,
  ).length;
  const lastStopped = queue.done.at(-1)?.stoppedByUser ?? false;

  function toggle(scenario: string, checked: boolean) {
    setPicked((current) => {
      const base = current ?? selected;
      return checked
        ? [...new Set([...base, scenario])]
        : base.filter((id) => id !== scenario);
    });
  }

  function start() {
    resetRecordPathLatch();
    startQueue(selected);
  }

  if (scenarios.scenarios.length === 0) {
    return (
      <Empty className="mx-auto max-w-md py-16">
        <EmptyHeader>
          <EmptyTitle>No scenarios found</EmptyTitle>
          <EmptyDescription>
            The engine reported no readable scenarios to run.
          </EmptyDescription>
        </EmptyHeader>
      </Empty>
    );
  }

  return (
    <div className="mx-auto flex max-w-5xl flex-col gap-4">
      <Card>
        <CardHeader>
          <CardTitle className="text-sm font-medium">Scenarios</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-2">
          {scenarios.scenarios.map((scenario) => (
            <label
              key={scenario.id}
              className="flex items-center gap-3 rounded-lg border border-neutral-200 p-3 dark:border-neutral-800"
            >
              <Checkbox
                checked={selected.includes(scenario.id)}
                onCheckedChange={(checked) => {
                  toggle(scenario.id, checked);
                }}
              />
              <span className="flex-1">
                <span className="block text-sm font-medium">
                  {scenario.display_name ?? scenario.id}
                </span>
                <span className="block text-xs text-neutral-500">
                  {scenarioSummary(scenario, data.scenarios.scenarios, runs.runs)}
                </span>
              </span>
            </label>
          ))}
          <div className="flex items-center justify-between pt-1">
            <span className="text-xs text-neutral-500">
              {selectionLabel(selected, data.scenarios.scenarios, runs.runs)}
            </span>
            <Button
              onClick={start}
              disabled={selected.length === 0 || liveActive || queueBusy()}
            >
              Start
            </Button>
          </div>
        </CardContent>
      </Card>

      {finished ? (
        <Card>
          <CardHeader className="flex-row items-center justify-between">
            <CardTitle className="text-base">
              {lastStopped
                ? `Stopped — ${String(recordedCount)} ${plural(recordedCount, "run")} recorded`
                : `Done — ${String(recordedCount)} ${plural(recordedCount, "run")} recorded`}
            </CardTitle>
            <Button
              variant="outline"
              onClick={() => {
                go({ kind: "dashboard" });
              }}
            >
              Back to dashboard
            </Button>
          </CardHeader>
          <CardContent className="flex flex-col gap-1">
            {queue.done.map((entry, index) => (
              <p
                key={`${entry.scenario}-${String(index)}`}
                className="text-sm text-neutral-600 dark:text-neutral-400"
              >
                {entry.scenario} —{" "}
                {entryOutcome(entry)}
              </p>
            ))}
          </CardContent>
        </Card>
      ) : (
        <Card>
          <CardHeader className="flex-row items-center justify-between">
            <CardTitle className="text-sm font-medium">Live</CardTitle>
            {liveActive && (
              <Button
                variant="destructive"
                onClick={() => {
                  setStopAsk(true);
                }}
              >
                Stop
              </Button>
            )}
          </CardHeader>
          <CardContent className="flex flex-col gap-2">
            {recordPath && (
              <p className="text-sm text-neutral-600 dark:text-neutral-400">
                Recorded: {fileNameOf(recordPath)}
              </p>
            )}
            {live.status === "starting" && (
              <p className="text-sm text-neutral-600 dark:text-neutral-400">
                Starting {live.scenario}…
              </p>
            )}
            {live.status === "stopping" && (
              <p className="text-sm text-neutral-600 dark:text-neutral-400">
                Stopping {live.scenario}…
              </p>
            )}
            {live.status === "running" && (
              <RunningView
                live={live}
                historyPerPassMs={(() => {
                  const liveScenario = data.scenarios.scenarios.find(
                    (s) => s.id === live.scenario,
                  );
                  return liveScenario
                    ? estimateRunMs(liveScenario, data.scenarios.scenarios, runs.runs)
                    : null;
                })()}
              />
            )}
            {live.status === "ended" && (
              <div className="flex flex-col gap-1">
                <EndedSummary live={live} />
                {queue.remaining.length > 0 && (
                  <p className="text-xs text-neutral-500">
                    Next: {queue.remaining[0]}
                  </p>
                )}
              </div>
            )}
            {live.status === "idle" && queue.remaining.length === 0 && (
              <p className="text-sm text-neutral-500">
                Pick scenarios and press Start; they run one after another.
              </p>
            )}
          </CardContent>
        </Card>
      )}

      <AlertDialog open={stopAsk} onOpenChange={setStopAsk}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>A run is in progress — stop it?</AlertDialogTitle>
            <AlertDialogDescription>
              The current run records nothing and the rest of the queue is
              cleared. Runs that already finished are kept.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel
              onClick={() => {
                setStopAsk(false);
              }}
            >
              Keep running
            </AlertDialogCancel>
            <AlertDialogAction
              onClick={() => {
                setStopAsk(false);
                stopQueue();
              }}
            >
              Stop run
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
}

function EndedSummary({ live }: { readonly live: EndedLive }) {
  if (live.stoppedByUser) {
    return (
      <p className="text-sm text-neutral-600 dark:text-neutral-400">
        Stopped by user.
      </p>
    );
  }
  if (live.exit !== null && live.exit !== 0) {
    return (
      <p className="text-sm text-red-600">
        {live.stderrTail || `Run failed with exit ${String(live.exit)}`}
      </p>
    );
  }
  return (
    <p className="text-sm text-neutral-600 dark:text-neutral-400">
      Run finished.
    </p>
  );
}

function entryOutcome(entry: QueueDone): string {
  if (entry.stoppedByUser) return "stopped, recorded nothing";
  if (entry.skipped) return "skipped — another run was active";
  if (entry.timedOut) return "no end signal — check this run";
  return entry.exit === 0 ? "recorded" : "failed, recorded nothing";
}

function RunningView({
  live,
  historyPerPassMs,
}: {
  readonly live: RunningLive;
  readonly historyPerPassMs: number | null;
}) {
  const rate = lastRate(live.events);
  const pct = live.total > 0 ? (live.done / live.total) * 100 : null;
  const run = wholeRunProgress(live, historyPerPassMs, useRepeatClock(live));
  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-baseline gap-x-3 text-sm">
        <span className="font-medium">{live.scenario}</span>
        <span className="text-neutral-500">
          {live.repeats > 1 &&
            `repeat ${String(live.repeat + 1)}/${String(live.repeats)} · `}
          {live.phase}
        </span>
        {friendlyRate(rate ?? 0) && (
          <span className="text-neutral-500">{friendlyRate(rate ?? 0)}</span>
        )}
      </div>
      {run.pct !== null && (
        <div className="flex flex-col gap-1">
          <Progress value={run.pct} />
          <p className="text-xs text-neutral-500">
            whole run · {run.label}
          </p>
        </div>
      )}
      <div className="flex flex-col gap-1">
        <Progress value={pct} />
        <p className="text-xs text-neutral-500">
          {live.phase} · {live.done}/{live.total}
          {live.etaMs !== null && ` · ETA ${formatEta(live.etaMs)}`}
        </p>
      </div>
      <div className="rounded-md bg-neutral-50 p-2 font-mono text-xs leading-5 dark:bg-neutral-900">
        {live.events.slice(-8).map((event, index) => (
          <p key={index}>{terseEvent(event, live.repeats)}</p>
        ))}
      </div>
    </div>
  );
}

/// The whole-run estimate times the current repeat from when the
/// repeat index last moved; the stream's elapsed fields are
/// phase-scoped and cannot serve. The clock is maintained by the
/// live-run subscription in the telemetry store, so nothing mutates
/// during render; a repeat the store has not clocked yet reads as 0,
/// which can only overestimate progress for one frame.
function useRepeatClock(live: RunningLive): number {
  const { clock } = useStore($runTelemetry);
  if (
    clock !== null &&
    clock.scenario === live.scenario &&
    clock.repeat === live.repeat
  ) {
    return clock.startedAt;
  }
  return 0;
}

function wholeRunProgress(
  live: RunningLive,
  historyPerPassMs: number | null,
  repeatStartedAt: number,
): { pct: number | null; label: string } {
  if (live.repeats < 1) return { pct: null, label: "" };
  // Completed repeats this run are definite; their measured durations
  // refine the estimate as the run progresses.
  const completedDurations = live.events
    .filter((event): event is Extract<RunStreamEvent, { event: "repeat_done" }> => event.event === "repeat_done")
    .map((event) => event.duration_ms);
  const measured =
    completedDurations.length > 0
      ? completedDurations.reduce((sum, value) => sum + value, 0) /
        completedDurations.length
      : historyPerPassMs;
  // With a single pass and no duration to estimate against, the
  // phase bar already tells the whole story.
  if (measured === null || measured <= 0) {
    return { pct: null, label: "" };
  }
  const completed = live.repeat;
  const inRepeat = Math.min(1, (Date.now() - repeatStartedAt) / measured);
  const fraction = Math.min(1, (completed + inRepeat) / live.repeats);
  const label = `~${String(Math.round(fraction * 100))}% · ETA ${formatEta(
    Math.max(0, (1 - fraction) * measured * live.repeats),
  )}`;
  return { pct: fraction * 100, label };
}

function terseEvent(event: RunStreamEvent, repeats: number): string {
  switch (event.event) {
    case "run_start": {
      const passes =
        event.repeats > 1 ? `${String(event.repeats)} repeats` : "single pass";
      return `run ${event.scenario} · ${passes}`;
    }
    case "progress": {
      const rate = friendlyRate(event.rate_per_sec);
      const repeatPrefix =
        event.repeats > 1
          ? `repeat ${String(event.repeat)}/${String(event.repeats)} · `
          : "";
      const rateSuffix = rate ? ` · ${rate}` : "";
      return `${repeatPrefix}${event.phase} ${String(event.done)}/${String(event.total)}${rateSuffix}`;
    }
    case "repeat_done": {
      const prefix = repeats > 1 ? `repeat ${String(event.repeat)} ` : "";
      return `${prefix}done · ${minutesLabel(event.duration_ms)}`;
    }
    case "run_end":
      return event.record_path
        ? `run ended · recorded ${fileNameOf(event.record_path)}`
        : `run ended · exit ${String(event.exit)}`;
    case "gui_stream_end":
      return event.stopped_by_user
        ? "stopped by user"
        : `stream closed · exit ${String(event.exit)}`;
  }
}

function lastRate(events: RunStreamEvent[]): number | null {
  for (let i = events.length - 1; i >= 0; i--) {
    const event = events[i];
    if (event?.event === "progress") return event.rate_per_sec;
  }
  return null;
}

function scenarioSummary(
  scenario: ScenarioDoc,
  scenarios: ScenarioDoc[],
  runs: RunSummaryDoc[],
): string {
  const parts: string[] = [];
  if (scenario.corpus_size !== null) parts.push(`${String(scenario.corpus_size)} emails`);
  const estimate = estimateRunMs(scenario, scenarios, runs);
  parts.push(
    estimate === null
      ? "no timed runs yet"
      : `~${String(Math.max(1, Math.round(estimate / 60000)))} min`,
  );
  return parts.join(" · ");
}

/// Predicted cost of one run of a scenario. With the scenario's own
/// history: the median duration per pass (each run's duration
/// divided by its repeat count, so old 3-repeat runs weigh correctly).
/// Without: the median per-email cost across ALL graded runs,
/// multiplied by this inbox's size — the formula that predicts cost
/// for a scenario that has never run.
function estimateRunMs(
  scenario: ScenarioDoc,
  scenarios: ScenarioDoc[],
  runs: RunSummaryDoc[],
): number | null {
  // Only runs of the same inbox count: an older, smaller inbox ran
  // faster for reasons that say nothing about this scenario's cost.
  const own = runs
    .filter(
      (run) =>
        run.scenario === scenario.id &&
        run.graded &&
        run.world_hash === scenario.world_hash &&
        typeof run.duration_ms === "number" &&
        run.repeats_ok > 0,
    )
    .map((run) => (run.duration_ms as number) / run.repeats_ok);
  if (own.length > 0) {
    const sorted = [...own].sort((a, b) => a - b);
    return sorted[Math.floor(sorted.length / 2)] ?? null;
  }
  if (scenario.corpus_size === null || scenario.corpus_size <= 0) {
    return perPassMedianMs(runs, scenario.id);
  }
  const corpusOf = (id: string) =>
    scenarios.find((entry) => entry.id === id)?.corpus_size ?? null;
  const perEmail = runs
    .filter(
      (run) =>
        run.graded &&
        typeof run.duration_ms === "number" &&
        run.repeats_ok > 0 &&
        (corpusOf(run.scenario) ?? 0) > 0,
    )
    .map(
      (run) =>
        (run.duration_ms as number) /
        run.repeats_ok /
        (corpusOf(run.scenario) as number),
    );
  if (perEmail.length === 0) return null;
  const sorted = [...perEmail].sort((a, b) => a - b);
  const medianPerEmail = sorted[Math.floor(sorted.length / 2)] ?? 0;
  return medianPerEmail * scenario.corpus_size;
}

function perPassMedianMs(runs: RunSummaryDoc[], scenario: string): number | null {
  const durations = runs
    .filter(
      (run) =>
        run.scenario === scenario &&
        run.graded &&
        typeof run.duration_ms === "number" &&
        run.repeats_ok > 0,
    )
    .map((run) => (run.duration_ms as number) / run.repeats_ok);
  if (durations.length === 0) return null;
  const sorted = [...durations].sort((a, b) => a - b);
  return sorted[Math.floor(sorted.length / 2)] ?? null;
}

function selectionLabel(
  selected: string[],
  scenarios: ScenarioDoc[],
  runs: RunSummaryDoc[],
): string {
  if (selected.length === 0) return "Nothing selected";
  const unit = selected.length === 1 ? "scenario" : "scenarios";
  const estimates = selected
    .map((id) => {
      const scenario = scenarios.find((entry) => entry.id === id);
      return scenario
        ? estimateRunMs(scenario, scenarios, runs)
        : perPassMedianMs(runs, id);
    })
    .filter((estimate): estimate is number => estimate !== null);
  const unmeasured = selected.length - estimates.length;
  const total = estimates.reduce((sum, value) => sum + value, 0);
  let cost: string;
  if (estimates.length === 0) {
    cost = "no timing yet";
  } else if (total >= 7_200_000) {
    cost = `~${(total / 3_600_000).toFixed(1)} h`;
  } else {
    cost = `~${String(Math.max(1, Math.round(total / 60000)))} min`;
  }
  const note = unmeasured > 0 ? ` (${String(unmeasured)} unmeasured)` : "";
  return `${String(selected.length)} ${unit} · ${cost}${note}`;
}

/// Speeds read as whole numbers with the unit carrying the scale:
/// below one per second, the per-minute form holds the signal. A
/// zero rate (the ask phase reports none) renders nothing.
function friendlyRate(perSec: number): string | null {
  if (perSec <= 0) return null;
  if (perSec >= 1) return `${String(Math.round(perSec))}/s`;
  return `${String(Math.max(1, Math.round(perSec * 60)))}/min`;
}

function fileNameOf(path: string): string {
  return path.split("/").at(-1) ?? path;
}

function formatEta(etaMs: number | null): string {
  if (etaMs === null) return "—";
  const totalSeconds = Math.round(etaMs / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  return hours > 0
    ? `${String(hours)}:${String(minutes).padStart(2, "0")}`
    : `${String(minutes)}:${String(seconds).padStart(2, "0")}`;
}

function minutesLabel(ms: number): string {
  return ms >= 3_600_000
    ? `~${(ms / 3_600_000).toFixed(1)} h`
    : `~${String(Math.max(1, Math.round(ms / 60000)))} min`;
}

function plural(count: number, word: string): string {
  return count === 1 ? word : `${word}s`;
}
