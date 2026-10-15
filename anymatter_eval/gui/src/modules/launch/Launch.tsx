import { useStore } from "@nanostores/react";
import { useEffect, useRef, useState, type ReactNode } from "react";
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
import { Badge } from "@/components/ui/badge";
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
  CardAskLast,
  CardAskValue,
  CardFact,
  OwnedEndedOutcome,
  RunCard,
  RunSummaryDoc,
  ScenarioDoc,
} from "../engine/types";
import { go } from "../nav/store";
import { readRuns } from "../engine/client";
import { $liveRun, deadCard, displayCard } from "../runs/live";
import { stepLine, type StepLine, type StepMeasure } from "../runs/nowLine";
import { OwnerPill } from "../runs/OwnerPill";
import { $launchQueue, queueBusy, startQueue, stopQueue, type QueueDone } from "./queue";
import { $launchData, loadLaunch } from "./store";

export default function Launch() {
  const data = useStore($launchData);
  const queue = useStore($launchQueue);
  const live = useStore($liveRun);
  const [picked, setPicked] = useState<string[] | null>(null);
  const [stopAsk, setStopAsk] = useState(false);

  // The scenario of the newest graded run is the natural default pick,
  // applied until the user touches the checkboxes.
  const newestRun =
    data.status === "ready"
      ? data.runs.runs.find((run) => run.graded)
      : undefined;
  const selected = picked ?? (newestRun ? [newestRun.scenario] : []);

  const shown = displayCard(live);
  // An ended run owns the story when one exists; only otherwise does a
  // stale card of a run that died stand in for it.
  const dead = shown === null && live.ownedEnded === null ? deadCard(live) : null;
  const liveActive = shown !== null || live.pendingStart !== null;

  useEffect(() => {
    if (data.status === "loading") void loadLaunch();
  }, [data.status]);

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
    <div className="mx-auto flex min-h-0 w-full max-w-5xl flex-1 flex-col gap-4">
      <Card>
        <CardHeader>
          <CardTitle className="text-sm font-medium">Scenarios</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-2">
          {scenarios.scenarios.map((scenario) => (
            <label
              key={scenario.id}
              className={`flex items-center gap-3 rounded-lg border border-neutral-200 p-3 dark:border-neutral-800 ${
                scenario.readable ? "" : "cursor-not-allowed opacity-50"
              }`}
            >
              <Checkbox
                checked={selected.includes(scenario.id)}
                disabled={!scenario.readable}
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
        <Card className="flex min-h-0 flex-1 flex-col">
          <CardHeader className="flex-row items-center justify-between">
            <CardTitle className="text-sm font-medium">Live</CardTitle>
            {(shown?.kind === "owned" || live.pendingStart !== null) && (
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
          <CardContent className="flex min-h-0 flex-1 flex-col gap-2">
            {shown && <RunningCardView card={shown.card} />}
            {live.pendingStart !== null && !shown && (
              <p className="text-sm text-neutral-600 dark:text-neutral-400">
                Starting {live.pendingStart}…
              </p>
            )}
            {live.ownedEnded && (
              <div className="flex flex-col gap-1">
                <EndedSummary ended={live.ownedEnded} />
                {queue.remaining.length > 0 && (
                  <p className="text-xs text-neutral-500">
                    Next: {queue.remaining[0]}
                  </p>
                )}
              </div>
            )}
            {dead && <DeadCardEnd card={dead} />}
            {!shown && live.pendingStart === null && !live.ownedEnded && !dead && queue.remaining.length === 0 && (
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

/// The live card, rendered from the whiteboard. One layout for both
/// run kinds; the pill beside the header names whose run it is.
function RunningCardView({
  card,
}: {
  readonly card: RunCard;
}) {
  const whole = wholeRunProgress(card);
  const step = stepLine(card);
  const failedRepeats = failedRepeatIndices(card.events);
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2">
      <div className="flex flex-wrap items-baseline gap-x-3 text-sm">
        <span className="font-medium">{card.scenario}</span>
        <span className="text-neutral-500">{headerLine(card)}</span>
        <OwnerPill card={card} />
      </div>
      {failedRepeats.length > 0 && (
        <p className="text-sm text-red-600">
          {failedRepeats
            .map((index) => `repeat ${String(index + 1)} failed`)
            .join(", ")}
        </p>
      )}
      <Progress value={whole} aria-label="whole run" />
      {step !== null && (
        <div className="flex flex-col gap-1">
          <Progress
            value={(card.done / card.total) * 100}
            aria-label={`${card.phase} phase`}
          />
          <StepLineView step={step} />
        </div>
      )}
      <PhaseDetail card={card} />
    </div>
  );
}

/// The step line as grouped label·value pairs: the phase noun and the
/// unit labels muted, the counted values in tabular numerals.
function StepLineView({ step }: { readonly step: StepLine }) {
  return (
    <p className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5 text-xs">
      <span className="font-medium text-muted-foreground">{step.phase}</span>
      <span aria-hidden className="text-muted-foreground">·</span>
      <Measure measure={step.counts} />
      {step.percent !== null && (
        <>
          <span aria-hidden className="text-muted-foreground">·</span>
          <span className="tabular-nums">{step.percent}</span>
        </>
      )}
      {step.rate !== null && (
        <>
          <span aria-hidden className="text-muted-foreground">·</span>
          <Measure measure={step.rate} />
        </>
      )}
      {step.eta !== null && (
        <>
          <span aria-hidden className="text-muted-foreground">·</span>
          <Measure measure={step.eta} />
        </>
      )}
    </p>
  );
}

function Measure({ measure }: { readonly measure: StepMeasure }) {
  return (
    <span className="flex items-baseline gap-1 text-muted-foreground">
      <span className="tabular-nums text-foreground">{measure.value}</span>
      <span>{measure.label}</span>
    </span>
  );
}

/// The freshest completed ask pair, beneath the in-flight question:
/// the question it answered muted, the answer in full when the ask
/// produced one (a failed or formless ask writes null — no blank
/// clamped line), then the typed value chip and the tool badge in
/// the step line's measure language. FR answers render as-is. The
/// pair is replaced only when the next answer lands on a later card.
function AskLastPair({ pair }: { readonly pair: CardAskLast }) {
  const value = pair.value === null ? null : askValueMeasure(pair.value);
  return (
    <div className="flex flex-col gap-0.5 border-t border-border pt-1.5">
      <p className="line-clamp-2 text-xs text-muted-foreground">
        {pair.question}
      </p>
      {pair.answer !== null && pair.answer !== "" && (
        <p className="line-clamp-3 text-sm text-neutral-700 dark:text-neutral-300">
          {pair.answer}
        </p>
      )}
      <p className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5 text-xs">
        {value !== null && <Measure measure={value} />}
        <Badge variant="secondary">{toolLabel(pair.tool)}</Badge>
      </p>
    </div>
  );
}

/// The engine's fallback tool labels (docs.rs ask_tool_label) are
/// internal vocabulary; the known ones read as user-facing words and
/// a real router action (counts, calendar, facts, …) passes through.
const TOOL_LABELS: Record<string, string> = {
  "form-value": "typed value",
  no_match: "no match",
  text: "text",
};

function toolLabel(tool: string): string {
  return TOOL_LABELS[tool] ?? tool;
}

/// The pair's typed value as a measure: the kind as the muted label,
/// the matching payload as the tabular value. A kind without its
/// payload renders no chip.
function askValueMeasure(value: CardAskValue): StepMeasure | null {
  switch (value.kind) {
    case "date":
      return value.date === null ? null : { label: "date", value: value.date };
    case "number":
      return value.number === null
        ? null
        : { label: "number", value: String(value.number) };
    case "text":
      return value.text === null ? null : { label: "text", value: value.text };
    default:
      return null;
  }
}

/// The active phase's own detail, wiped clean on every phase change:
/// each phase renders only its fields, so a lens still carrying the
/// previous phase's email or matter can never linger into the next.
/// Both phases read like a lens on the last completed unit: the
/// header names it, the rows under it belong to it, and the count
/// badge is the run-long total.
function PhaseDetail({ card }: { readonly card: RunCard }) {
  if (card.ask !== null) {
    // The strip in the app shell keeps the now; this slot also keeps
    // the freshest completed answer beneath the in-flight question.
    const pair = card.ask_last ?? null;
    return (
      <div className="flex min-h-0 flex-1 flex-col gap-1.5">
        <p className="line-clamp-3 text-sm text-neutral-700 dark:text-neutral-300">
          {card.ask.question}
        </p>
        {pair !== null && <AskLastPair pair={pair} />}
      </div>
    );
  }
  if (card.phase === "extracting") {
    return (
      <div className="flex min-h-0 flex-1 flex-col gap-2">
        {card.last_email !== null && <LastEmailHeader email={card.last_email} />}
        <TailSection
          label="Facts"
          badge={`${String(card.facts_total)} extracted`}
          hasRows={card.email_facts.length > 0}
          empty="No facts yet — they appear as emails are read."
        >
          <ul className="divide-y divide-border">
            {card.email_facts.map((fact, index) => (
              <FactRow key={index} fact={fact} />
            ))}
          </ul>
        </TailSection>
      </div>
    );
  }
  if (card.phase === "filing") {
    return (
      <div className="flex min-h-0 flex-1 flex-col gap-2">
        {card.last_matter !== null && <MatterHeader matter={card.last_matter} />}
        <TailSection
          label="Filed here"
          badge={`${String(card.filings_total)} filed`}
          hasRows={card.matter_emails.length > 0}
          empty="No emails filed yet — they appear as mail is filed."
        >
          <ul className="divide-y divide-border">
            {card.matter_emails.map((subject, index) => (
              <li
                key={`${subject}-${String(index)}`}
                className="truncate py-2 text-sm first:pt-0 last:pb-0"
              >
                {subject}
              </li>
            ))}
          </ul>
        </TailSection>
      </div>
    );
  }
  return null;
}

/// The last completed email, presented like one entry in a mail
/// client: an avatar circle with the sender's initial, the sender in
/// bold beside it, the subject below — a distinct block, not text
/// lines blending into the facts list. Replaced when the next email
/// completes.
function LastEmailHeader({
  email,
}: {
  readonly email: { sender: string; subject: string };
}) {
  return (
    <div className="flex items-center gap-3 rounded-lg border border-neutral-200 bg-neutral-50 p-3 dark:border-neutral-800 dark:bg-neutral-900">
      <span
        aria-hidden
        className="flex h-9 w-9 shrink-0 items-center justify-center rounded-full bg-neutral-200 text-sm font-semibold text-neutral-700 dark:bg-neutral-700 dark:text-neutral-200"
      >
        {leadingInitial(email.sender)}
      </span>
      <span className="flex min-w-0 flex-col">
        <span className="truncate text-sm font-semibold text-neutral-900 dark:text-neutral-100">
          {email.sender}
        </span>
        <span className="truncate text-sm text-neutral-500 dark:text-neutral-400">
          {email.subject}
        </span>
      </span>
    </div>
  );
}

/// The matter of the last filing, in the same header-block shape.
function MatterHeader({ matter }: { readonly matter: string }) {
  return (
    <div className="flex items-center gap-3 rounded-lg border border-neutral-200 bg-neutral-50 p-3 dark:border-neutral-800 dark:bg-neutral-900">
      <span
        aria-hidden
        className="flex h-9 w-9 shrink-0 items-center justify-center rounded-full bg-neutral-200 text-sm font-semibold text-neutral-700 dark:bg-neutral-700 dark:text-neutral-200"
      >
        {leadingInitial(matter)}
      </span>
      <span className="flex min-w-0 flex-col">
        <span className="truncate text-sm font-semibold text-neutral-900 dark:text-neutral-100">
          {matter}
        </span>
      </span>
    </div>
  );
}

function leadingInitial(text: string): string {
  // Array.from iterates whole code points: an emoji-led sender must
  // show the whole character, never one half of its surrogate pair.
  return Array.from(text.trim())[0]?.toUpperCase() ?? "";
}

/// A tail area that describes itself: a small muted caption with a
/// count badge above, then the rows in a following scroll box — or a
/// one-line empty state so the area never sits blank.
function TailSection({
  label,
  badge,
  hasRows,
  empty,
  children,
}: {
  readonly label: string;
  readonly badge: string;
  readonly hasRows: boolean;
  readonly empty: string;
  readonly children: ReactNode;
}) {
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-1.5">
      <div className="flex items-center gap-1.5">
        <span className="text-xs font-medium text-muted-foreground">
          {label}
        </span>
        <Badge variant="secondary">{badge}</Badge>
      </div>
      {hasRows ? (
        <FollowTail>{children}</FollowTail>
      ) : (
        <Empty className="flex-1 justify-center rounded-lg py-6">
          <EmptyHeader>
            <EmptyDescription>{empty}</EmptyDescription>
          </EmptyHeader>
        </Empty>
      )}
    </div>
  );
}

/// The bounded tail box: rows oldest first, newest pinned to the
/// bottom. The view follows the newest row only while the reader
/// sits at the bottom; scrolled up, rows accumulate silently. The
/// box fills the card's remaining height and scrolls internally only
/// when the rows overflow it.
function FollowTail({ children }: { readonly children: ReactNode }) {
  const boxRef = useRef<HTMLDivElement | null>(null);
  const followRef = useRef(true);

  useEffect(() => {
    const box = boxRef.current;
    if (box === null || !followRef.current) return;
    box.scrollTop = box.scrollHeight;
  });

  return (
    <div
      ref={boxRef}
      onScroll={() => {
        const box = boxRef.current;
        if (box === null) return;
        followRef.current =
          box.scrollHeight - box.scrollTop - box.clientHeight < 8;
      }}
      className="min-h-0 flex-1 overflow-y-auto rounded-md bg-muted/40 p-2 leading-5"
    >
      {children}
    </div>
  );
}

/// A bare integer subject is the store's message-id key on
/// message-scoped facts — negative for imported mail — never a
/// displayable entity, so it renders as nothing and no internal id
/// (let alone a negative number) can reach the screen.
function displaySubject(subject: string): string | null {
  return /^[+-]?\d+$/.test(subject.trim()) ? null : subject;
}

function FactRow({ fact }: { readonly fact: CardFact }) {
  const subject = displaySubject(fact.subject);
  return (
    <li className="flex items-start gap-2 py-2 first:pt-0 last:pb-0">
      <Badge variant="secondary" className="mt-0.5 shrink-0">
        {fact.kind}
      </Badge>
      <span className="min-w-0 text-sm">
        {subject !== null && (
          <>
            <span className="font-medium">{subject}</span>
            <span className="text-muted-foreground"> — </span>
          </>
        )}
        <span className="text-muted-foreground">{fact.predicate}</span>{" "}
        <span>{fact.value}</span>
      </span>
    </li>
  );
}

function EndedSummary({ ended }: { readonly ended: OwnedEndedOutcome }) {
  if (ended.stoppedByUser) {
    return (
      <p className="text-sm text-neutral-600 dark:text-neutral-400">
        Stopped by user.
      </p>
    );
  }
  if (ended.exit !== null && ended.exit !== 0) {
    return (
      <p className="text-sm text-red-600">
        {ended.stderrTail || `Run failed with exit ${String(ended.exit)}`}
      </p>
    );
  }
  // Keyed by the run id so a next run's summary starts from a fresh
  // fetch instead of showing the previous record's verdict.
  return <RecordOutcome key={ended.runId ?? "none"} runId={ended.runId} />;
}

/// The record verdict of a clean-looking exit: the run record, keyed
/// by the card's run id, tells ok from failed repeats from a run that
/// produced nothing scoreable. Fetched once per run id; until it
/// lands (or without a record) the plain finish line stands.
function RecordOutcome({ runId }: { readonly runId: string | null }) {
  const [outcome, setOutcome] = useState<RunOutcome | null>(null);

  useEffect(() => {
    if (runId === null) return;
    let cancelled = false;
    readRuns()
      .then((doc) => {
        if (cancelled) return;
        const run = doc.runs.find((entry) => entry.id === runId);
        if (run) setOutcome(recordOutcome(run));
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [runId]);

  if (outcome === null) {
    return (
      <p className="text-sm text-neutral-600 dark:text-neutral-400">
        Run finished.
      </p>
    );
  }
  return (
    <p
      className={
        outcome === "failed"
          ? "text-sm text-red-600"
          : "text-sm text-neutral-600 dark:text-neutral-400"
      }
    >
      {`Run finished — outcome ${outcome}.`}
    </p>
  );
}

/// The run record's verdict over its repeats: any failed repeat is a
/// failed run; otherwise graded means ok and ungraded means the run
/// produced nothing scoreable.
function recordOutcome(run: RunSummaryDoc): RunOutcome {
  if (run.repeats_failed > 0) return "failed";
  return run.graded ? "ok" : "skipped";
}

/// A dead card is a heartbeat loss, not proof of how the run ended:
/// the record may already be written (the run died after recording
/// but before its card was deleted). The record's own verdict wins;
/// the abrupt line only stands when no record is found.
function DeadCardEnd({ card }: { readonly card: RunCard }) {
  const [verdict, setVerdict] = useState<"abrupt" | RunOutcome | null>(null);

  useEffect(() => {
    let cancelled = false;
    readRuns()
      .then((doc) => {
        if (cancelled) return;
        const run = doc.runs.find((entry) => entry.id === card.run_id);
        setVerdict(run === undefined ? "abrupt" : recordOutcome(run));
      })
      .catch(() => {
        if (!cancelled) setVerdict("abrupt");
      });
    return () => {
      cancelled = true;
    };
  }, [card.run_id]);

  if (verdict === null) return null;
  if (verdict === "abrupt") {
    return (
      <p className="text-sm text-red-600">
        {card.scenario} — ended abruptly at {formatClock(card.alive_at_unix_ms)}
      </p>
    );
  }
  return (
    <p
      className={
        verdict === "failed"
          ? "text-sm text-red-600"
          : "text-sm text-neutral-600 dark:text-neutral-400"
      }
    >
      {`${card.scenario} — heartbeats lost — finished ${verdict}.`}
    </p>
  );
}

type RunOutcome = "ok" | "skipped" | "failed";

/// One decoded engine `--json-events` line, the shape behind the
/// card's failed-repeat verdict. Field sets mirror
/// anymatter_eval/src/run_events.rs; additive fields are ignored and
/// absent ones decode to safe defaults.
type RunEventLine =
  | { kind: "run_start"; scenario: string | null }
  | {
      kind: "progress";
      phase: string;
      done: number;
      total: number;
      ratePerSec: number;
    }
  | { kind: "repeat_done"; repeat: number; status: string }
  | { kind: "run_end"; score: string; exit: number | null };

function parseRunEvent(line: string): RunEventLine | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(line);
  } catch {
    return null;
  }
  if (typeof parsed !== "object" || parsed === null) return null;
  const fields = parsed as { event?: unknown };
  switch (fields.event) {
    case "run_start": {
      const { scenario } = parsed as { scenario?: unknown };
      return {
        kind: "run_start",
        scenario: typeof scenario === "string" ? scenario : null,
      };
    }
    case "progress": {
      const { phase, done, total, rate_per_sec } = parsed as {
        phase?: unknown;
        done?: unknown;
        total?: unknown;
        rate_per_sec?: unknown;
      };
      if (
        typeof phase !== "string" ||
        typeof done !== "number" ||
        typeof total !== "number"
      ) {
        return null;
      }
      return {
        kind: "progress",
        phase,
        done,
        total,
        ratePerSec: typeof rate_per_sec === "number" ? rate_per_sec : 0,
      };
    }
    case "repeat_done": {
      const { repeat, status } = parsed as { repeat?: unknown; status?: unknown };
      if (typeof repeat !== "number" || typeof status !== "string") return null;
      return { kind: "repeat_done", repeat, status };
    }
    case "run_end": {
      const { score, exit } = parsed as { score?: unknown; exit?: unknown };
      return {
        kind: "run_end",
        score: typeof score === "string" ? score : "",
        exit: typeof exit === "number" ? exit : null,
      };
    }
    default:
      return null;
  }
}

/// The zero-based indices of repeats the event tail reported as
/// failed, via the shared event parser.
function failedRepeatIndices(events: string[]): number[] {
  const indices: number[] = [];
  for (const line of events) {
    const parsed = parseRunEvent(line);
    if (parsed?.kind === "repeat_done" && parsed.status === "failed") {
      indices.push(parsed.repeat);
    }
  }
  return indices;
}

function entryOutcome(entry: QueueDone): string {
  if (entry.stoppedByUser) return "stopped, recorded nothing";
  if (entry.skipped) return "skipped — another run was active";
  if (entry.timedOut) return "no end signal — check this run";
  return entry.exit === 0 ? "recorded" : "failed, recorded nothing";
}

function scenarioSummary(
  scenario: ScenarioDoc,
  scenarios: ScenarioDoc[],
  runs: RunSummaryDoc[],
): string {
  // An unreadable scenario cannot launch; its summary (when the doc
  // carries one) or the plain reason is the visible hint.
  if (!scenario.readable) {
    return scenario.summary ?? "manifest unreadable";
  }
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

/// The run's progress-emitting steps in engine emission order: the
/// pipeline drain's extracting → filing → embedding, then the ask
/// loop's counter. This is the card's real phase vocabulary — the
/// engine's other phases (readiness, ingest, labels) emit no progress
/// events, so the card never carries their names.
const RUN_STEPS: readonly string[] = [
  "extracting",
  "filing",
  "embedding",
  "ask",
];

/// Whole-run progress across the run's steps and repeats: completed
/// steps plus the live step's own fraction, spread over the repeats.
/// A phase outside [`RUN_STEPS`] (the card's pre-tick "starting", a
/// future token) falls back to the repeat-based fraction so the bar
/// neither lies nor vanishes. Card repeats are 1-based.
function wholeRunProgress(card: RunCard): number {
  const stepFraction = card.total > 0 ? card.done / card.total : 0;
  const stepIndex = RUN_STEPS.indexOf(card.phase);
  const withinRun =
    stepIndex >= 0
      ? (stepIndex + stepFraction) / RUN_STEPS.length
      : stepFraction;
  const overall = (card.repeat - 1 + withinRun) / card.repeats;
  return Math.min(1, Math.max(0, overall)) * 100;
}

/// The header line beside the scenario id: the repeat position when
/// the run has more than one repeat, plus the live elapsed time. The
/// phase itself is named once — in the step line — so the header
/// claims no step of its own.
function headerLine(card: RunCard): string {
  const parts: string[] = [];
  if (card.repeats > 1) {
    parts.push(`repeat ${String(card.repeat)} of ${String(card.repeats)}`);
  }
  parts.push(`running for ${elapsedLabel(card.elapsed_ms)}`);
  return parts.join(" · ");
}

/// Elapsed time reads compactly: `25min` below an hour, `1h 05min`
/// from an hour up.
function elapsedLabel(elapsedMs: number): string {
  const minutes = Math.max(1, Math.round(elapsedMs / 60000));
  if (minutes < 60) return `${String(minutes)}min`;
  const hours = Math.floor(minutes / 60);
  return `${String(hours)}h ${String(minutes % 60).padStart(2, "0")}min`;
}

function formatClock(unixMs: number): string {
  const date = new Date(unixMs);
  return `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
}

function plural(count: number, word: string): string {
  return count === 1 ? word : `${word}s`;
}
