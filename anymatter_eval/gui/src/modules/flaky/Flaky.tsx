import { useStore } from "@nanostores/react";
import { useEffect } from "react";
import { Badge } from "@/components/ui/badge";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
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
import type { FlakyRow } from "./store";
import { $flaky, loadFlaky } from "./store";

export default function Flaky() {
  const state = useStore($flaky);

  useEffect(() => {
    if (state.status === "loading") void loadFlaky();
  }, [state.status]);

  if (state.status === "loading") {
    return <p className="text-sm text-neutral-500">Loading…</p>;
  }
  if (state.status === "error") {
    return <p className="text-sm text-red-600">{state.message}</p>;
  }
  if (state.status === "empty") {
    return (
      <Empty className="mx-auto max-w-md py-16">
        <EmptyHeader>
          <EmptyTitle>No graded runs yet</EmptyTitle>
          <EmptyDescription>
            Run the eval once and the flaky check reads its reports.
          </EmptyDescription>
        </EmptyHeader>
      </Empty>
    );
  }

  const { summary } = state;

  return (
    <div className="mx-auto flex max-w-5xl flex-col gap-4">
      <Card>
        <CardHeader>
          <CardTitle className="text-base">Real or luck</CardTitle>
          <p className="text-xs text-neutral-500">
            {summary.scenario} · last {summary.windowSize} graded run
            {summary.windowSize === 1 ? "" : "s"}
          </p>
        </CardHeader>
        <CardContent>
          <p className="text-sm text-neutral-600 dark:text-neutral-400">
            verdict flips between the three passes of one run read as luck;
            changes that hold across runs read as real
          </p>
        </CardContent>
      </Card>

      {summary.skipped > 0 && (
        <p className="text-xs text-neutral-500">
          {summary.skipped} {summary.skipped === 1 ? "run" : "runs"} skipped
        </p>
      )}

      <Card>
        <CardContent>
          {summary.rows.length === 0 ? (
            <p className="text-sm text-neutral-500">No readable reports.</p>
          ) : (
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>Question</TableHead>
                  <TableHead>Passes per run</TableHead>
                  <TableHead>Flips</TableHead>
                  <TableHead>Reading</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {summary.rows.map((row) => (
                  <TableRow key={row.qid}>
                    <TableCell className="font-medium" data-testid="q-id">
                      {row.qid}
                    </TableCell>
                    <TableCell className="font-mono text-xs">
                      {row.runChips.join(" · ")}
                    </TableCell>
                    <TableCell className="tabular-nums text-xs">
                      {row.withinFlips} within · {row.acrossFlips} across
                    </TableCell>
                    <TableCell>
                      <Badge variant={readingVariant(row.reading)}>
                        {row.reading}
                      </Badge>
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          )}
        </CardContent>
      </Card>
    </div>
  );
}

function readingVariant(reading: FlakyRow["reading"]) {
  if (reading === "flaky") return "destructive" as const;
  if (reading === "moved") return "default" as const;
  return "outline" as const;
}
