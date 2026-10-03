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
import Dashboard from "./modules/dashboard/Dashboard";
import { $liveRun, stopRun } from "./modules/runs/live";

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

  const runLive =
    live.status === "running" ||
    live.status === "starting" ||
    live.status === "stopping";

  // Once the run actually ends (stop tears the process group down),
  // the pending close goes through.
  useEffect(() => {
    if (closeAsk && !runLive) {
      void getCurrentWindow().close();
    }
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
          {page.kind === "runs" && <Placeholder title="Runs" />}
          {page.kind === "run" && <Placeholder title={`Run ${page.runId}`} />}
          {page.kind === "question" && (
            <Placeholder title={`Question ${page.qid}`} />
          )}
          {page.kind === "compare" && <Placeholder title="Compare" />}
          {page.kind === "launch" && <Placeholder title="Launch" />}
          {page.kind === "flaky" && <Placeholder title="Flaky" />}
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
            <AlertDialogAction onClick={() => void stopRun()}>
              Stop and close
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </TooltipProvider>
  );
}

function Placeholder({ title }: { title: string }) {
  return (
    <div className="py-16 text-center text-sm text-neutral-500">
      {title} — coming next
    </div>
  );
}
