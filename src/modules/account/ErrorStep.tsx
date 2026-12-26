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
  const step = flow.step;
  if (step.name !== "error") return null;
  const canStartOver =
    step.code === "source_exists" || step.code === "rollback_failed";
  return (
    <>
      <DialogHeader>
        <DialogTitle>{step.title}</DialogTitle>
        {step.detail !== null && (
          <DialogDescription role="alert">
            {step.detail}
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
