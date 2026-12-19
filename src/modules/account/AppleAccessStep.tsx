import {
  Alert,
  AlertDescription,
  AlertTitle,
} from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import type { AddAccountFlow } from "./useAddAccountFlow";

export default function AppleAccessStep({
  flow,
}: {
  readonly flow: AddAccountFlow;
}) {
  return (
    <>
      <DialogHeader>
        <DialogTitle>
          AnyMatter would like to read your Mail
        </DialogTitle>
        <DialogDescription>
          Continue in System Settings — this dialog waits here.
        </DialogDescription>
      </DialogHeader>
      <Alert>
        <AlertTitle>
          AnyMatter would like to read your Mail so that you can
          search it and ask questions about it.
        </AlertTitle>
        <AlertDescription>
          Full Disk Access is a broad Mac permission that macOS grants
          app by app, and it covers far more than Mail. AnyMatter only
          reads your Mail data and never writes anything. You can
          change this later in System Settings.
        </AlertDescription>
      </Alert>
      <div className="grid gap-2">
        <Button type="button" onClick={flow.registerSourceAndOpenSettings}>
          Open System Settings
        </Button>
        <p className="text-xs text-muted-foreground">
          Waiting for Full Disk Access — this dialog continues on its
          own once it's granted.
        </p>
      </div>
      <div className="flex justify-end">
        <Button
          type="button"
          variant="link"
          size="sm"
          className="text-muted-foreground"
          onClick={flow.relaunchInstead}
        >
          Relaunch instead
        </Button>
      </div>
    </>
  );
}
