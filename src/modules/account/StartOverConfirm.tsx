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

// Start over on a first-run error step means wiping the whole store —
// the same operation the swap confirmation guards, so it gets the same
// warning.
export default function StartOverConfirm({
  flow,
}: {
  readonly flow: AddAccountFlow;
}) {
  return (
    <AlertDialogContent>
      <AlertDialogHeader>
        <AlertDialogTitle>Start over?</AlertDialogTitle>
        <AlertDialogDescription>{WIPE_ALL_WARNING}</AlertDialogDescription>
      </AlertDialogHeader>
      <AlertDialogFooter>
        <AlertDialogCancel>Cancel</AlertDialogCancel>
        <AlertDialogAction onClick={flow.confirmStartOver}>
          Wipe and start over
        </AlertDialogAction>
      </AlertDialogFooter>
    </AlertDialogContent>
  );
}
