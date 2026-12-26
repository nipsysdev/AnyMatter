import {
  AlertDialog,
} from "@/components/ui/alert-dialog";
import {
  Dialog,
  DialogContent,
} from "@/components/ui/dialog";
import ErrorStep from "./ErrorStep";
import MboxStep from "./MboxStep";
import ProgressStep from "./ProgressStep";
import StartOverConfirm from "./StartOverConfirm";
import SwapConfirm from "./SwapConfirm";
import { useAddAccountFlow } from "./useAddAccountFlow";
import type { AccountDialogMode } from "./store";

export default function AddAccountDialog({
  mode,
}: {
  readonly mode: AccountDialogMode;
}) {
  const flow = useAddAccountFlow(mode);
  const keepOpen = (event: { preventDefault(): void }) => {
    if (!flow.closable) event.preventDefault();
  };

  return (
    <>
      <Dialog
        open={flow.step.name !== "closed"}
        onOpenChange={(open) => {
          if (!open) flow.close();
        }}
      >
        <DialogContent
          aria-describedby={undefined}
          showCloseButton={flow.closable}
          onEscapeKeyDown={keepOpen}
          onPointerDownOutside={keepOpen}
          onInteractOutside={keepOpen}
          className="sm:max-w-md"
        >
          {flow.step.name === "mbox" && <MboxStep flow={flow} />}
          {flow.step.name === "progress" && <ProgressStep flow={flow} />}
          {flow.step.name === "error" && <ErrorStep flow={flow} />}
        </DialogContent>
      </Dialog>
      <AlertDialog
        open={flow.swapTarget !== null}
        onOpenChange={(open) => {
          if (!open) flow.cancelSwap();
        }}
      >
        <SwapConfirm flow={flow} />
      </AlertDialog>
      <AlertDialog
        open={flow.startOverPending}
        onOpenChange={(open) => {
          if (!open) flow.cancelStartOver();
        }}
      >
        <StartOverConfirm flow={flow} />
      </AlertDialog>
    </>
  );
}
