import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import {
  Alert,
  AlertDescription,
  AlertTitle,
} from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Progress } from "@/components/ui/progress";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";

function AddAccountDialogScratch() {
  return (
    <Dialog defaultOpen>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Add account</DialogTitle>
          <DialogDescription>Connect a mail account.</DialogDescription>
        </DialogHeader>
        <RadioGroup defaultValue="imap">
          <RadioGroupItem value="imap" aria-label="IMAP account" />
          <RadioGroupItem value="gmail" aria-label="Gmail account" />
        </RadioGroup>
        <Progress value={42} />
        <Alert>
          <AlertTitle>Heads up</AlertTitle>
          <AlertDescription>Account setup is in progress.</AlertDescription>
        </Alert>
        <Button type="button">Connect account</Button>
      </DialogContent>
    </Dialog>
  );
}

describe("add-account dialog foundation", () => {
  it("mounts the five shadcn/ui parts with their roles and labels", () => {
    render(<AddAccountDialogScratch />);

    expect(
      screen.getByRole("dialog", { name: /add account/i }),
    ).toBeDefined();
    expect(
      screen.getByRole("button", { name: "Connect account" }),
    ).toBeDefined();
    expect(screen.getByRole("radiogroup")).toBeDefined();
    expect(screen.getByRole("radio", { name: "IMAP account" })).toBeDefined();
    expect(screen.getByRole("radio", { name: "Gmail account" })).toBeDefined();
    const progress = screen.getByRole("progressbar");
    expect(progress).toBeDefined();
    // shadcn/ui's Progress renders the value as the indicator's
    // transform; the Radix root stays data-state="indeterminate".
    // eslint-disable-next-line testing-library/no-node-access
    const indicator = progress.querySelector('[data-slot="progress-indicator"]');
    expect(indicator?.getAttribute("style")).toContain("translateX(-58%)");
    expect(screen.getByRole("alert").textContent).toContain("Heads up");
  });
});
