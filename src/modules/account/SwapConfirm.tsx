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

// The swap target is the dropped file's path; name it the way the
// dialog did when the user chose it.
function basenameLabel(path: string | null): string | null {
  if (path === null) return null;
  const lastSlash = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  return path.slice(lastSlash + 1);
}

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
          {basenameLabel(flow.swapTarget) ?? "a .mbox file"}?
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
