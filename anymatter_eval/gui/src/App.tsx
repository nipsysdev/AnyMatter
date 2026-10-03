import { useStore } from "@nanostores/react";
import { go, $page, type Page } from "./modules/nav/store";

const NAV: { label: string; page: Page }[] = [
  { label: "Dashboard", page: { kind: "dashboard" } },
  { label: "Runs", page: { kind: "runs" } },
  { label: "Launch", page: { kind: "launch" } },
  { label: "Compare", page: { kind: "compare" } },
  { label: "Flaky", page: { kind: "flaky" } },
];

export default function App() {
  const page = useStore($page);

  return (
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
        <h1 className="text-lg font-semibold">
          {page.kind === "dashboard" && "Dashboard"}
          {page.kind === "runs" && "Runs"}
          {page.kind === "run" && `Run ${page.runId}`}
          {page.kind === "question" && `Question ${page.qid}`}
          {page.kind === "compare" && "Compare"}
          {page.kind === "launch" && "Launch"}
          {page.kind === "flaky" && "Flaky"}
        </h1>
      </main>
    </div>
  );
}
