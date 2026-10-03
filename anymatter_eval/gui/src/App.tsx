import { useEffect, useState } from "react";
import { useStore } from "@nanostores/react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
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
import { TooltipProvider } from "@/components/ui/tooltip";
import { $page, go, type Page } from "./modules/nav/store";
import Compare from "./modules/compare/Compare";
import Dashboard from "./modules/dashboard/Dashboard";
import { loadDashboard } from "./modules/dashboard/store";
import Flaky from "./modules/flaky/Flaky";
import Launch from "./modules/launch/Launch";
import { queueBusy, stopQueue } from "./modules/launch/queue";
import QuestionPage from "./modules/runs/QuestionPage";
import RunDetail from "./modules/runs/RunDetail";
import RunsList from "./modules/runs/RunsList";
import { $liveRun } from "./modules/runs/live";
import { refreshRuns } from "./modules/runs/refresh";
import { invoke } from "@tauri-apps/api/core";

const NAV: { label: string; page: Page }[] = [
  { label: "Dashboard", page: { kind: "dashboard" } },
  { label: "Runs", page: { kind: "runs" } },
  { label: "Launch", page: { kind: "launch" } },
  { label: "Compare", page: { kind: "compare" } },
  { label: "Flaky", page: { kind: "flaky" } },
];

export default function App() {
  const page = useStore($page);
  const live = useStore($liveRun);
  const [closeAsk, setCloseAsk] = useState(false);

  // Rust blocks a window close while a run is live and pings this
  // event instead; the user decides between stopping or staying open.
  useEffect(() => {
    const subscription = listen("close-requested-while-running", () => {
      setCloseAsk(true);
    });
    return () => {
      void subscription.then((unlisten) => unlisten());
    };
  }, []);

  // A finished run changes the history every history view shows:
  // refresh eagerly so navigating anywhere lands on current data.
  useEffect(() => {
    return $liveRun.subscribe((value) => {
      if (value.status === "ended") {
        void loadDashboard();
        refreshRuns();
      }
    });
  }, []);

  // Re-entering a history page re-reads it; the reads are local and
  // cheap, and staleness here cost a real confused minute.
  useEffect(() => {
    if (page.kind === "dashboard") void loadDashboard();
    if (page.kind === "runs") refreshRuns();
  }, [page.kind]);

  const runLive =
    live.status === "running" ||
    live.status === "starting" ||
    live.status === "stopping";

  // Backend truth gates the pending close: the store can read idle
  // (e.g. after a webview reload) while an engine run is still alive,
  // and a mid-start spawn has no store presence at all.
  useEffect(() => {
    if (!closeAsk || runLive || queueBusy()) return;
    let cancelled = false;
    void (async () => {
      for (let attempt = 0; attempt < 40; attempt++) {
        // A transient IPC failure must read as "still busy" — closing
        // on an error could cut a live run off from its window.
        const busy = await invoke<boolean>("run_status").catch(() => true);
        if (cancelled) return;
        if (!busy) {
          void getCurrentWindow().close();
          return;
        }
        await new Promise((resolve) => setTimeout(resolve, 500));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [closeAsk, runLive]);

  return (
    <TooltipProvider>
      <div className="flex h-screen">
        <nav className="w-44 shrink-0 border-r border-neutral-200 p-3 dark:border-neutral-800">
          {NAV.map((item) => (
            <button
              key={item.label}
              className="block w-full rounded px-3 py-1.5 text-left text-sm hover:bg-neutral-100 dark:hover:bg-neutral-800"
              onClick={() => go(item.page)}
            >
              {item.label}
            </button>
          ))}
        </nav>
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
            <AlertDialogCancel onClick={() => setCloseAsk(false)}>
              Keep running
            </AlertDialogCancel>
            <AlertDialogAction
              onClick={() => {
                stopQueue();
                // Backend-direct: after a webview reload the store
                // reads idle while the engine still runs — the store
                // must not gate the stop.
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
