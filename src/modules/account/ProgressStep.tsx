import {
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Progress } from "@/components/ui/progress";
import type { AddAccountFlow } from "./useAddAccountFlow";

export default function ProgressStep({
  flow,
}: {
  readonly flow: AddAccountFlow;
}) {
  const view = flow.view;
  if (view.name !== "progress") return null;
  return (
    <>
      {flow.closeReady ? (
        <DialogHeader>
          <DialogTitle>Connected</DialogTitle>
          <DialogDescription>
            AnyMatter keeps building its search index in the background.
          </DialogDescription>
        </DialogHeader>
      ) : (
        <DialogHeader>
          <DialogTitle>
            {view.source === "apple"
              ? "Reading Apple Mail"
              : `Importing ${view.fileLabel ?? "your file"}`}
          </DialogTitle>
          <DialogDescription>{flow.progressLineText}</DialogDescription>
        </DialogHeader>
      )}
      <Progress value={flow.progressPercent} />
    </>
  );
}
