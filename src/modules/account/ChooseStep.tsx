import {
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import JobsRow from "../jobs/JobsRow";
import IngestRow from "../ingest/IngestRow";
import NoticeRow from "../store/NoticeRow";
import type { AddAccountFlow } from "./useAddAccountFlow";
import type { SourceKind } from "./ipc";

export default function ChooseStep({
  flow,
}: {
  readonly flow: AddAccountFlow;
}) {
  return (
    <>
      <DialogHeader>
        <DialogTitle>Connect a mail source</DialogTitle>
        <DialogDescription>
          {flow.closable
            ? "AnyMatter reads one source at a time. Switching replaces the current one."
            : "AnyMatter reads your mail locally so you can search it and ask questions about it. Choose where your mail comes from."}
        </DialogDescription>
      </DialogHeader>
      <RadioGroup
        value={flow.selection ?? ""}
        onValueChange={(value) => {
          flow.choose(value as SourceKind);
        }}
        className="gap-2"
      >
        <label className="flex cursor-pointer items-start gap-3 rounded-lg border border-border p-3 transition-colors hover:bg-accent">
          <RadioGroupItem value="apple" className="mt-0.5" />
          <span className="grid gap-0.5">
            <span className="text-sm font-medium">Apple Mail</span>
            <span className="text-xs text-muted-foreground">
              Read your Apple Mail in place. Needs Full Disk Access —
              a broad Mac permission granted in System Settings.
            </span>
          </span>
        </label>
        <label className="flex cursor-pointer items-start gap-3 rounded-lg border border-border p-3 transition-colors hover:bg-accent">
          <RadioGroupItem value="mbox" className="mt-0.5" />
          <span className="grid gap-0.5">
            <span className="text-sm font-medium">A .mbox file</span>
            <span className="text-xs text-muted-foreground">
              Import a mail archive file. No extra permission needed.
            </span>
          </span>
        </label>
      </RadioGroup>
      <Button type="button" disabled={flow.selection === null} onClick={flow.continueFromChoose}>
        Continue
      </Button>
      {flow.closable && flow.currentSource !== null && (
        <div className="flex flex-col gap-1.5 border-t pt-3">
          <span className="text-xs font-medium text-muted-foreground">
            Connection
          </span>
          <IngestRow />
          <NoticeRow />
          <JobsRow />
        </div>
      )}
    </>
  );
}
