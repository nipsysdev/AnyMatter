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
import { $liveRun } from "./modules/runs/live";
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

  // A finished run changes the history every page shows — reload all
  // of it in the background (the toolbar indicator shows the work).
  useEffect(() => {
    return $liveRun.subscribe((value) => {
      if (value.status === "ended") {
        void refreshAllData();
      }
    });
  }, []);

  const [closeAsk, setCloseAsk] = useState(false);
  const [stopAsk, setStopAsk] = useState(false);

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

  const runLive =
    live.status === "running" ||
    live.status === "starting" ||
    live.status === "stopping";

  // Backend truth gates the pending close: the store can read idle
  // (e.g. after a webview reload) while an engine run is still alive,
  // and a mid-start spawn has no store presence at all.
  useEffect(() => {
    if (!closeAsk || runLive || queueActive) return;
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
  }, [closeAsk, runLive, queueActive]);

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
              onStop={() => {
                setStopAsk(true);
              }}
            />
          </div>
        </header>
        <main className="flex-1 overflow-auto p-6">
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
                stopQueue();
                // Backend-direct: after a webview reload the store
                // reads idle while the engine still runs — the store
                // must not gate the stop.
                void invoke("run_stop").catch(() => undefined);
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
                stopQueue();
                void invoke("run_stop").catch(() => undefined);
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
/// into the launch page), live status plus Stop while a run or queue
/// is going.
function RunControl({
  live,
  queueActive,
  onStop,
}: {
  readonly live: ReturnType<typeof $liveRun.get>;
  readonly queueActive: boolean;
  readonly onStop: () => void;
}) {
  if (live.status === "running") {
    return (
      <div className="flex items-center gap-3 text-xs text-neutral-500">
        <span className="max-w-52 truncate font-medium text-neutral-700 dark:text-neutral-300">
          {live.scenario}
        </span>
        <span>
          {live.repeats > 1 &&
            `repeat ${String(live.repeat + 1)}/${String(live.repeats)} · `}
          {live.phase}
          {live.total > 0 && ` · ${String(live.done)}/${String(live.total)}`}
        </span>
        <Button size="sm" variant="destructive" onClick={onStop}>
          Stop run
        </Button>
      </div>
    );
  }
  if (live.status === "starting" || live.status === "stopping" || queueActive) {
    const scenario = "scenario" in live ? live.scenario : "";
    return (
      <div className="flex items-center gap-3 text-xs text-neutral-500">
        <span>
          {live.status === "stopping" ? "Stopping" : "Starting"}{" "}
          {scenario || "queue"}…
        </span>
        {live.status !== "stopping" && (
          <Button size="sm" variant="destructive" onClick={onStop}>
            Stop run
          </Button>
        )}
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
