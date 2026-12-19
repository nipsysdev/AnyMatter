import {
  AlertDialog,
} from "@/components/ui/alert-dialog";
import {
  Dialog,
  DialogContent,
} from "@/components/ui/dialog";
import AppleAccessStep from "./AppleAccessStep";
import ChooseStep from "./ChooseStep";
import ErrorStep from "./ErrorStep";
import MboxStep from "./MboxStep";
import ProgressStep from "./ProgressStep";
import SwapConfirm from "./SwapConfirm";
import { useAddAccountFlow } from "./useAddAccountFlow";
import type { AccountDialogMode } from "./store";

export default function AddAccountDialog({
  mode,
}: {
  readonly mode: AccountDialogMode;
}) {
  const flow = useAddAccountFlow(mode);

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
          onEscapeKeyDown={(event) => {
            if (!flow.closable) event.preventDefault();
          }}
          onPointerDownOutside={(event) => {
            if (!flow.closable) event.preventDefault();
          }}
          onInteractOutside={(event) => {
            if (!flow.closable) event.preventDefault();
          }}
          className="sm:max-w-md"
        >
          {flow.step.name === "choose" && <ChooseStep flow={flow} />}
          {flow.step.name === "apple-access" && <AppleAccessStep flow={flow} />}
          {flow.step.name === "mbox" && <MboxStep flow={flow} />}
          {flow.view.name === "progress" && <ProgressStep flow={flow} />}
          {flow.view.name === "error" && <ErrorStep flow={flow} />}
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
    </>
  );
}
