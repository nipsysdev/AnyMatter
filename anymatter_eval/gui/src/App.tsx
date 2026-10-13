import { useEffect, useState } from "react";
import { useStore } from "@nanostores/react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  Activity,
  ArrowLeftRight,
  History,
  LayoutDashboard,
  Play,
  RotateCw,
} from "lucide-react";
import { invoke } from "@tauri-apps/api/core";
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
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { TooltipProvider } from "@/components/ui/tooltip";
import { $page, go, type Page } from "./modules/nav/store";
import Compare from "./modules/compare/Compare";
import Dashboard from "./modules/dashboard/Dashboard";
import Flaky from "./modules/flaky/Flaky";
import Launch from "./modules/launch/Launch";
import { $launchQueue, queueBusy, stopQueue } from "./modules/launch/queue";
import QuestionPage from "./modules/runs/QuestionPage";
import RunDetail from "./modules/runs/RunDetail";
import RunsList from "./modules/runs/RunsList";
import { OwnerPill } from "./modules/runs/OwnerPill";
import {
  connectLiveRuns,
  displayCard,
  isOwnedCard,
  $liveRun,
  type LiveRunState,
} from "./modules/runs/live";
import { nowLine } from "./modules/runs/nowLine";
import { $refreshing, refreshAllData } from "./modules/data/refresh";

const NAV: { label: string; icon: typeof LayoutDashboard; page: Page }[] = [
  { label: "Dashboard", icon: LayoutDashboard, page: { kind: "dashboard" } },
  { label: "Runs", icon: History, page: { kind: "runs" } },
  { label: "Launch", icon: Play, page: { kind: "launch" } },
  { label: "Compare", icon: ArrowLeftRight, page: { kind: "compare" } },
  { label: "Flaky", icon: Activity, page: { kind: "flaky" } },
];

export default function App() {
  const page = useStore($page);
  const live = useStore($liveRun);
  const refreshing = useStore($refreshing) > 0;
  // Subscribe so the queue's store changes re-render the control.
  useStore($launchQueue);
  const queueActive = queueBusy();

  // Warm every page at start: the first visit anywhere lands on data
  // that is already in memory.
  useEffect(() => {
    void refreshAllData();
  }, []);

  // Live-run state comes from the backend's card stream: an initial
  // read (so a mid-run webview reload shows the run again) plus
  // change events, for owned and foreign runs alike.
  useEffect(() => connectLiveRuns(), []);

  const [closeAsk, setCloseAsk] = useState(false);
  const [stopAsk, setStopAsk] = useState(false);
  // A stop that reports nothing stopped or fails outright must not
  // vanish silently — the message stands by the Stop button until the
  // next attempt or a short timeout.
  const [stopFailure, setStopFailure] = useState<string | null>(null);

  const requestStop = () => {
    stopQueue();
    // Backend-direct: after a webview reload the store reads idle
    // while the engine still runs — the store must not gate the stop.
    void invoke<boolean>("run_stop")
      .then((stopped) => {
        setStopFailure(
          stopped ? null : "Nothing was stopped — the run may have just ended.",
        );
      })
      .catch(() => {
        setStopFailure("Stop failed — try again.");
      });
  };

  useEffect(() => {
    if (stopFailure === null) return;
    const timer = setTimeout(() => {
      setStopFailure(null);
    }, 5000);
    return () => {
      clearTimeout(timer);
    };
  }, [stopFailure]);

  // Rust blocks a window close while a run is live and pings this
  // event instead; the user decides between stopping or staying open.
  useEffect(() => {
    const subscription = listen("close-requested-while-running", () => {
      setCloseAsk(true);
    });
    return () => {
      void subscription.then((unlisten) => {
        unlisten();
      });
    };
  }, []);

  // The pending-close concern is the GUI's OWN run only: the Rust
  // close gate checks the spawned process, not cards — a foreign run
  // must never keep this window from closing.
  const shown = displayCard(live);
  const ownRunLive =
    (shown !== null && isOwnedCard(shown.card)) ||
    live.pendingStart !== null ||
    queueActive;

  // Backend truth gates the pending close: the store can read idle
  // (e.g. after a webview reload) while an engine run is still alive,
  // and a mid-start spawn has no store presence at all.
  useEffect(() => {
    if (!closeAsk || ownRunLive) return;
    // Holder instead of a bare `let` flag: the literal initializer
    // narrows a plain boolean to `false` inside the async loop, which
    // would hide the cleanup's cancellation from the type checker.
    const cancelled = { current: false };
    void (async () => {
      for (let attempt = 0; attempt < 40; attempt++) {
        // A transient IPC failure must read as "still busy" — closing
        // on an error could cut a live run off from its window.
        const busy = await invoke<boolean>("run_status").catch(() => true);
        if (cancelled.current) return;
        if (!busy) {
          void getCurrentWindow().close();
          return;
        }
        await new Promise((resolve) => setTimeout(resolve, 500));
      }
    })();
    return () => {
      cancelled.current = true;
    };
  }, [closeAsk, ownRunLive]);

  return (
    <TooltipProvider>
      <div className="flex h-screen flex-col">
        <header className="flex h-12 shrink-0 items-center justify-between border-b border-neutral-200 px-3 dark:border-neutral-800">
          <nav className="flex items-center gap-1" aria-label="Main">
            {NAV.map((item) => {
              const active = page.kind === item.page.kind;
              const Icon = item.icon;
              return (
                <Tooltip key={item.label}>
                  <TooltipTrigger
                    aria-label={item.label}
                    aria-current={active ? "page" : undefined}
                    className={`rounded-md p-2 ${
                      active
                        ? "bg-neutral-100 text-neutral-900 dark:bg-neutral-800 dark:text-neutral-100"
                        : "text-neutral-500 hover:bg-neutral-100 hover:text-neutral-900 dark:hover:bg-neutral-800 dark:hover:text-neutral-100"
                    }`}
                    onClick={() => {
                      go(item.page);
                    }}
                  >
                    <Icon className="h-4 w-4" />
                  </TooltipTrigger>
                  <TooltipContent>{item.label}</TooltipContent>
                </Tooltip>
              );
            })}
          </nav>
          <div className="flex items-center gap-2">
            <Tooltip>
              <TooltipTrigger
                aria-label="Refresh all data"
                className="rounded-md p-2 text-neutral-500 hover:bg-neutral-100 hover:text-neutral-900 dark:hover:bg-neutral-800 dark:hover:text-neutral-100"
                onClick={() => void refreshAllData()}
              >
                <RotateCw className={`h-4 w-4 ${refreshing ? "animate-spin" : ""}`} />
              </TooltipTrigger>
              <TooltipContent>Refresh all data</TooltipContent>
            </Tooltip>
            <RunControl
              live={live}
              queueActive={queueActive}
              stopFailure={stopFailure}
              onStop={() => {
                setStopAsk(true);
              }}
            />
          </div>
        </header>
        <main className="flex flex-1 flex-col overflow-auto p-6">
          {page.kind === "dashboard" && <Dashboard />}
          {page.kind === "runs" && <RunsList />}
          {page.kind === "run" && <RunDetail />}
          {page.kind === "question" && <QuestionPage />}
          {page.kind === "compare" && <Compare />}
          {page.kind === "launch" && <Launch />}
          {page.kind === "flaky" && <Flaky />}
        </main>
      </div>

      <AlertDialog
        open={stopAsk}
        onOpenChange={(open) => {
          if (!open) setStopAsk(false);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Stop the run?</AlertDialogTitle>
            <AlertDialogDescription>
              The interrupted run records nothing; earlier runs are
              untouched. Stopping shuts the engine and the model down.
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
                requestStop();
              }}
            >
              Stop run
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      <AlertDialog
        open={closeAsk}
        onOpenChange={(open) => {
          if (!open) setCloseAsk(false);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>A run is in progress — stop it?</AlertDialogTitle>
            <AlertDialogDescription>
              The interrupted run records nothing; earlier runs are
              untouched. Stopping shuts the engine and the model down.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel
              onClick={() => {
                setCloseAsk(false);
              }}
            >
              Keep running
            </AlertDialogCancel>
            <AlertDialogAction
              onClick={() => {
                requestStop();
              }}
            >
              Stop and close
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </TooltipProvider>
  );
}

/// The always-visible run section: quiet when idle (a start shortcut
/// into the launch page), live card status while any run is going —
/// this app's own run first, otherwise an externally started one,
/// which is watch-only. A pending spawn shows as starting. On the
/// Launch page the full live card is on screen, so the strip stands
/// down rather than print every one of its facts twice.
function RunControl({
  live,
  queueActive,
  stopFailure,
  onStop,
}: {
  readonly live: LiveRunState;
  readonly queueActive: boolean;
  readonly stopFailure: string | null;
  readonly onStop: () => void;
}) {
  const page = useStore($page);
  const shown = displayCard(live);
  if (
    page.kind === "launch" &&
    (shown !== null || live.pendingStart !== null || queueActive)
  ) {
    return null;
  }
  if (shown !== null) {
    const { kind, card } = shown;
    const line = nowLine(card);
    return (
      <div className="flex items-center gap-3 text-xs text-neutral-500">
        <span className="max-w-52 truncate font-medium text-neutral-700 dark:text-neutral-300">
          {card.scenario}
        </span>
        <span>
          {card.repeats > 1 &&
            `repeat ${String(card.repeat)}/${String(card.repeats)} · `}
          {card.phase}
          {card.total > 0 && ` · ${String(card.done)}/${String(card.total)}`}
        </span>
        {line !== null && (
          <span className="max-w-56 truncate">
            {`${line.verb} · ${line.text}`}
          </span>
        )}
        <OwnerPill card={card} />
        {stopFailure !== null && (
          <span role="status" className="text-red-600 dark:text-red-400">
            {stopFailure}
          </span>
        )}
        {kind === "owned" && (
          <Button size="sm" variant="destructive" onClick={onStop}>
            Stop run
          </Button>
        )}
      </div>
    );
  }
  if (live.pendingStart !== null || queueActive) {
    return (
      <div className="flex items-center gap-3 text-xs text-neutral-500">
        <span>Starting {live.pendingStart ?? "queue"}…</span>
        {stopFailure !== null && (
          <span role="status" className="text-red-600 dark:text-red-400">
            {stopFailure}
          </span>
        )}
        <Button size="sm" variant="destructive" onClick={onStop}>
          Stop run
        </Button>
      </div>
    );
  }
  return (
    <Button
      size="sm"
      onClick={() => {
        go({ kind: "launch" });
      }}
    >
      Start a run
    </Button>
  );
}
