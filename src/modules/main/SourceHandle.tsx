import "./SourceHandle.css";
import { useEffect, useRef, useState } from "react";
import { useStore } from "@nanostores/react";
import { $accountStatus, $importing } from "../account/store";
import { sourceIdentity } from "../account/identity";
import type { AccountStatus } from "../account/ipc";
import { $jobs, type JobsStatus } from "../jobs/store";
import {
  EtaTracker,
  selectActiveJob,
  type ProgressSample,
} from "../jobs/eta";
import {
  hasRecordedError,
  isPipelineBusy,
  selectPopoverStatus,
} from "../pipeline-status";
import { $mlxStatus, type MlxStatus } from "../mlx/store";
import { $storeStatus, type StoreStatus } from "../store/store";
import { percent } from "../../lib/format";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";

export type HandleIndicator =
  | { kind: "spinner" }
  | { kind: "progress"; percent: number }
  | { kind: "error" };

export type HandleState = { label: string; indicator: HandleIndicator | null };

// Re-render cadence while a job runs, so the estimate ages (and falls
// back to the plain count on a stall) even when no job event arrives.
const TICK_MS = 1_000;

// The ambient label cycling beside the loader while the pipeline works.
// Deliberately not state-driven: the words are a heartbeat, not a phase
// readout — the precise state stays in the popover.
const AMBIENT_WORDS = ["Reading…", "Indexing…", "Preparing…"];
const AMBIENT_ROTATE_MS = 3_000;
const AMBIENT_FADE_MS = 200;

function prefersReducedMotion(): boolean {
  // jsdom and older webviews may not carry matchMedia at all.
  return typeof window.matchMedia === "function"
    ? window.matchMedia("(prefers-reduced-motion: reduce)").matches
    : false;
}

// The header's one state: the owner's address stays the label, and the
// indicator carries everything else — an import spinner, a job loader,
// or the error dot whose details live in the popover. Import outranks
// everything; any recorded error outranks the other processing signals
// (the dot wins, processing indicators stop); any running job or a
// model that has not reached ready keeps a loader showing — the thin
// bar when the total is known, the spinner when it is not. The
// indicator being null means idle and healthy. The job pick is the
// popover's one selector (selectActiveJob), so both narrate the same
// job.
export function selectHandleState(
  account: AccountStatus | null,
  importing: boolean,
  mlx: MlxStatus | null,
  store: StoreStatus | null,
  jobs: JobsStatus | null,
): HandleState | null {
  if (account === null || account.source === null) return null;
  const identity = sourceIdentity(account);
  if (identity === null) return null;
  if (importing) return { label: identity, indicator: { kind: "spinner" } };
  if (hasRecordedError(mlx, store, jobs)) {
    return { label: identity, indicator: { kind: "error" } };
  }
  const runningJob = selectActiveJob(jobs);
  if (runningJob !== null) {
    return {
      label: identity,
      indicator: {
        kind: "progress",
        percent: percent(runningJob.processed, runningJob.total),
      },
    };
  }
  if (isPipelineBusy(importing, mlx, store, jobs))
    return { label: identity, indicator: { kind: "spinner" } };
  return { label: identity, indicator: null };
}

// The address shows in exactly one place at a time. While any
// processing is ongoing — an import, a running job, a model starting —
// the header is indicator-only and the popover carries the address;
// when idle, or on a recorded error (the red dot accompanies the
// address), the header shows the address and the popover drops the
// identity line.
export function isProcessingIndicator(
  indicator: HandleIndicator | null,
): boolean {
  return indicator !== null && indicator.kind !== "error";
}

function Indicator({ indicator }: { readonly indicator: HandleIndicator }) {
  if (indicator.kind === "spinner") {
    return <span className="source-handle-spinner" aria-hidden="true" />;
  }
  if (indicator.kind === "progress") {
    return (
      <span className="source-handle-progress" aria-hidden="true">
        <span
          className="source-handle-progress-fill"
          style={{ width: `${String(indicator.percent)}%` }}
        />
      </span>
    );
  }
  return <span className="source-handle-error-dot" aria-hidden="true" />;
}

function SourceHandle() {
  const account = useStore($accountStatus);
  const importing = useStore($importing);
  const mlx = useStore($mlxStatus);
  const store = useStore($storeStatus);
  const jobs = useStore($jobs);
  const [open, setOpen] = useState(false);
  // One reduced-motion read at mount: the label either rotates with its
  // soft cross-fade or holds the first word, still.
  const [reducedMotion] = useState(prefersReducedMotion);
  const [wordIndex, setWordIndex] = useState(0);
  const [fading, setFading] = useState(false);
  // Status inputs live in state, not refs: the estimate must only change
  // on job events and on the tick, never mid-render.
  const [snapshot, setSnapshot] = useState<{
    samples: ProgressSample[];
    nowMs: number;
  }>(() => ({ samples: [], nowMs: 0 }));
  const tracker = useRef<EtaTracker | null>(null);
  if (tracker.current === null) tracker.current = new EtaTracker();

  const activeJob = selectActiveJob(jobs);
  const hasActiveJob = activeJob !== null;

  useEffect(() => {
    const current = tracker.current;
    if (current === null) return;
    const observedAt = Date.now();
    current.observe(activeJob, observedAt);
    setSnapshot({ samples: current.samples(), nowMs: Date.now() });
  }, [activeJob]);

  useEffect(() => {
    if (!hasActiveJob) return;
    // Re-render once a second so the estimate ages (and falls back to
    // the plain count on a stall) even when no job event arrives.
    const interval = setInterval(() => {
      setSnapshot((previous) => ({ ...previous, nowMs: Date.now() }));
    }, TICK_MS);
    return () => {
      clearInterval(interval);
    };
  }, [hasActiveJob]);

  const busy = isPipelineBusy(importing, mlx, store, jobs);

  // A single timer owns the rotation: the word index changes only here,
  // so the one-second estimate tick never disturbs the cycle. Each word
  // fades out before the swap and the next one fades back in.
  useEffect(() => {
    if (!busy || reducedMotion) return undefined;
    let swap: ReturnType<typeof setTimeout> | undefined;
    const interval = setInterval(() => {
      setFading(true);
      swap = setTimeout(() => {
        setWordIndex((previous) => (previous + 1) % AMBIENT_WORDS.length);
        setFading(false);
      }, AMBIENT_FADE_MS);
    }, AMBIENT_ROTATE_MS);
    return () => {
      clearInterval(interval);
      if (swap !== undefined) clearTimeout(swap);
      setFading(false);
      setWordIndex(0);
    };
  }, [busy, reducedMotion]);

  const state = selectHandleState(account, importing, mlx, store, jobs);
  if (state === null) return null;
  const processing = isProcessingIndicator(state.indicator);

  const status = selectPopoverStatus(
    mlx,
    store,
    jobs,
    snapshot.samples,
    snapshot.nowMs,
  );

  return (
    <div className="source-handle">
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <button
            type="button"
            className="source-handle-button"
            aria-haspopup="dialog"
          >
            {!processing && (
              <span className="source-handle-name">{state.label}</span>
            )}
            {busy && (
              <span
                className={`source-handle-ambient${
                  fading ? " source-handle-ambient-fading" : ""
                }`}
              >
                {AMBIENT_WORDS[reducedMotion ? 0 : wordIndex]}
              </span>
            )}
            {state.indicator !== null && <Indicator indicator={state.indicator} />}
          </button>
        </PopoverTrigger>
        <PopoverContent className="w-64" align="start" aria-label={state.label}>
          {processing && (
            <div className="text-muted-foreground text-xs">{state.label}</div>
          )}
          <div className="text-muted-foreground text-xs" data-status={status.kind}>
            {status.text}
          </div>
        </PopoverContent>
      </Popover>
    </div>
  );
}

export default SourceHandle;
