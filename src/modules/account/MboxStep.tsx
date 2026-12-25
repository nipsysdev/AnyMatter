import {
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import JobsRow from "../jobs/JobsRow";
import NoticeRow from "../store/NoticeRow";
import MboxDropZone from "./MboxDropZone";
import type { AddAccountFlow } from "./useAddAccountFlow";

export default function MboxStep({
  flow,
}: {
  readonly flow: AddAccountFlow;
}) {
  return (
    <>
      <DialogHeader>
        <DialogTitle>Connect a .mbox file</DialogTitle>
        <DialogDescription>
          {flow.closable
            ? "AnyMatter reads one mail source at a time. Choosing another replaces it."
            : "Import a mail archive exported from your mail app. AnyMatter reads it locally so you can search it and ask questions about it."}
        </DialogDescription>
      </DialogHeader>
      <MboxDropZone onFile={flow.importFile} />
      {flow.closable && flow.currentSource !== null && (
        <div className="flex flex-col gap-1.5 border-t pt-3">
          <span className="text-xs font-medium text-muted-foreground">
            Connection
          </span>
          <NoticeRow />
          <JobsRow />
        </div>
      )}
    </>
  );
}
