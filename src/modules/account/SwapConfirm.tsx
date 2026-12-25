import {
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import type { AddAccountFlow } from "./useAddAccountFlow";
import { WIPE_ALL_WARNING } from "./copy";
import { fileLabel } from "./basename";

export default function SwapConfirm({
  flow,
}: {
  readonly flow: AddAccountFlow;
}) {
  return (
    <AlertDialogContent>
      <AlertDialogHeader>
        <AlertDialogTitle>
          Replace {flow.currentSource?.label ?? "your current source"} with{" "}
          {fileLabel(flow.swapTarget) ?? "a .mbox file"}?
        </AlertDialogTitle>
        <AlertDialogDescription>
          Switching replaces your current source. {WIPE_ALL_WARNING}
        </AlertDialogDescription>
      </AlertDialogHeader>
      <AlertDialogFooter>
        <AlertDialogCancel>Cancel</AlertDialogCancel>
        <AlertDialogAction onClick={flow.confirmSwap}>
          Replace and wipe
        </AlertDialogAction>
      </AlertDialogFooter>
    </AlertDialogContent>
  );
}
