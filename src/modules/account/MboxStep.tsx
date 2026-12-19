import { Button } from "@/components/ui/button";
import {
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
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
        <DialogTitle>Import a .mbox file</DialogTitle>
        <DialogDescription>
          Choose a mail archive exported from Apple Mail or another
          mail app.
        </DialogDescription>
      </DialogHeader>
      <MboxDropZone onFile={flow.importFile} />
      <div className="flex justify-end">
        <Button type="button" variant="outline" onClick={flow.backToChoose}>
          Back
        </Button>
      </div>
    </>
  );
}
