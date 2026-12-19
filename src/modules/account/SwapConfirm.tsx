import {
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { sourceName } from "./useAddAccountFlow";
import type { AddAccountFlow } from "./useAddAccountFlow";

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
          {sourceName(flow.swapTarget)}?
        </AlertDialogTitle>
        <AlertDialogDescription>
          Switching replaces your current source. Everything AnyMatter
          holds goes — the mail, the index, and every note, fact, and
          filing made on it. This cannot be undone.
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
