import { Button } from "@/components/ui/button";
import {
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import type { AddAccountFlow } from "./useAddAccountFlow";

export default function ErrorStep({
  flow,
}: {
  readonly flow: AddAccountFlow;
}) {
  const view = flow.view;
  if (view.name !== "error") return null;
  const canStartOver =
    view.code === "source_exists" || view.code === "rollback_failed";
  return (
    <>
      <DialogHeader>
        <DialogTitle>{view.title}</DialogTitle>
        {view.detail !== null && (
          <DialogDescription role="alert">
            {view.detail}
          </DialogDescription>
        )}
      </DialogHeader>
      <div className="flex justify-end gap-2">
        {canStartOver && (
          <Button type="button" variant="outline" onClick={flow.startOver}>
            Start over
          </Button>
        )}
        <Button type="button" variant="outline" onClick={flow.backToImport}>
          Back
        </Button>
        <Button type="button" onClick={flow.retryFromError}>
          Try again
        </Button>
      </div>
    </>
  );
}
