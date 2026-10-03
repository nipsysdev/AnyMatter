import { useEffect, useState } from "react";
import { useStore } from "@nanostores/react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Empty,
  EmptyDescription,
  EmptyHeader,
  EmptyTitle,
} from "@/components/ui/empty";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { readRuns } from "../engine/client";
import type { RunsDoc } from "../engine/types";
import { go } from "../nav/store";
import { $runsRefresh } from "./refresh";
import { durationLabel, whenLabel } from "./format";

const PAGE_SIZE = 20;

type RunsState =
  | { status: "loading" }
  | { status: "ready"; runs: RunsDoc }
  | { status: "error"; message: string };

export default function RunsList() {
  const [state, setState] = useState<RunsState>({ status: "loading" });
  const [visible, setVisible] = useState(PAGE_SIZE);
  const refresh = useStore($runsRefresh);

  useEffect(() => {
    let cancelled = false;
    setState({ status: "loading" });
    readRuns()
      .then((runs) => {
        if (!cancelled) setState({ status: "ready", runs });
      })
      .catch((error: unknown) => {
        if (!cancelled) {
          setState({
            status: "error",
            message: error instanceof Error ? error.message : String(error),
          });
        }
      });
    return () => {
      cancelled = true;
    };
  }, [refresh]);

  if (state.status === "loading") {
    return <p className="text-sm text-neutral-500">Loading…</p>;
  }
  if (state.status === "error") {
    return <p className="text-sm text-red-600">{state.message}</p>;
  }
  const unreadable = state.runs.unreadable.length;
  if (state.runs.runs.length === 0) {
    return (
      <div className="mx-auto flex max-w-5xl flex-col gap-3">
        {unreadable > 0 && <UnreadableBanner count={unreadable} />}
        <Empty className="mx-auto max-w-md py-16">
          <EmptyHeader>
            <EmptyTitle>
              {unreadable > 0 ? "No readable runs" : "No runs yet"}
            </EmptyTitle>
            <EmptyDescription>
              {unreadable > 0
                ? `${unreadable} record${unreadable === 1 ? "" : "s"} exist but could not be read.`
                : "Run the eval once to build history."}
            </EmptyDescription>
          </EmptyHeader>
        </Empty>
      </div>
    );
  }

  // The engine returns runs newest first; reveal them in pages so a
  // long-retained history stays scrollable.
  const shown = state.runs.runs.slice(0, visible);
  return (
    <div className="mx-auto flex max-w-5xl flex-col gap-3">
      {unreadable > 0 && <UnreadableBanner count={unreadable} />}
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead>When</TableHead>
            <TableHead>Scenario</TableHead>
            <TableHead>Inbox</TableHead>
            <TableHead>Passes</TableHead>
            <TableHead>Graded</TableHead>
            <TableHead className="text-right">Duration</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {shown.map((run) => (
            <TableRow
              key={run.id}
              data-testid="run-row"
              className="cursor-pointer"
              onClick={() => go({ kind: "run", runId: run.id })}
            >
              <TableCell className="tabular-nums">{whenLabel(run.created)}</TableCell>
              <TableCell>{run.scenario}</TableCell>
              <TableCell>
                <Badge variant="secondary">{run.world_hash.slice(0, 6)}</Badge>
              </TableCell>
              <TableCell className="tabular-nums">
                <span className="text-green-700 dark:text-green-400">{run.repeats_ok} ok</span>
                {run.repeats_failed > 0 && (
                  <span className="text-red-700 dark:text-red-400">
                    {" · "}
                    {run.repeats_failed} failed
                  </span>
                )}
              </TableCell>
              <TableCell>
                {run.graded ? (
                  <Badge>graded</Badge>
                ) : (
                  <span className="text-neutral-500">—</span>
                )}
              </TableCell>
              <TableCell className="text-right tabular-nums">
                {durationLabel(run.duration_ms)}
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
      {visible < state.runs.runs.length && (
        <Button variant="outline" className="mx-auto" onClick={() => setVisible((v) => v + PAGE_SIZE)}>
          Show more history
        </Button>
      )}
    </div>
  );
}

function UnreadableBanner({ count }: { count: number }) {
  return (
    <p className="text-xs text-amber-600 dark:text-amber-400">
      {count} record{count === 1 ? "" : "s"} could not be read (corrupt or from
      a newer engine) — not shown below.
    </p>
  );
}
