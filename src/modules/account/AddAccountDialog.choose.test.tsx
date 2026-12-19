import { describe, expect, it } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import AddAccountDialog from "./AddAccountDialog";
import {
  setupDialogTest,
} from "./dialog-test-helpers";
import { mockCommands } from "../../testing/mock-commands";

setupDialogTest();

describe("first-run choose step", () => {
  it("offers the two sources with the permission cost on the Apple Mail option", () => {
    mockCommands(() => null);
    render(<AddAccountDialog mode="first-run" />);

    expect(screen.getByRole("dialog", { name: "Connect a mail source" })).toBeDefined();
    expect(screen.getByRole("radio", { name: /Apple Mail/ })).toBeDefined();
    expect(screen.getByText(/Needs Full Disk Access/)).toBeDefined();
    expect(screen.getByRole("radio", { name: /\.mbox file/ })).toBeDefined();
  });

  it("is blocking: no close button, and Escape is refused", () => {
    mockCommands(() => null);
    render(<AddAccountDialog mode="first-run" />);

    expect(screen.queryByRole("button", { name: "Close" })).toBeNull();
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    expect(screen.getByRole("dialog")).toBeDefined();
  });

  it("keeps Continue disabled until a source is picked", () => {
    mockCommands(() => null);
    render(<AddAccountDialog mode="first-run" />);

    expect(
      screen.getByRole<HTMLButtonElement>("button", { name: "Continue" })
        .disabled,
    ).toBe(true);
  });

  it("wins the width override at the sm variant, replacing the vendored sm:max-w-sm", () => {
    mockCommands(() => null);
    render(<AddAccountDialog mode="first-run" />);

    const dialog = screen.getByRole("dialog");
    expect(dialog.className).toContain("sm:max-w-md");
    expect(dialog.className).not.toContain("sm:max-w-sm");
  });
});
