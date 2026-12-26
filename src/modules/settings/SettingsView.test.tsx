import { beforeEach, describe, expect, it } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import SettingsView from "./SettingsView";
import { COMMANDS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";
import {
  $accountDialog,
  $accountStatus,
  $accountStatusFailed,
} from "../account/store";
import { mboxAccount, noSourceAccount } from "../account/fixtures";
import { $mlxStatus } from "../mlx/store";
import { readyStatus } from "../mlx/fixtures";
import { $jobs } from "../jobs/store";
import { jobsStatus } from "../jobs/fixtures";
import { $storeStatus } from "../store/store";
import { storeStatus } from "../store/fixtures";

beforeEach(() => {
  // Reset before the mock install, never after it: the add-account
  // dialog's always-on progress subscription unlistens during RTL
  // cleanup, and an unlisten landing on a cleared mock rejects
  // unhandled.
  clearMocks();
  $accountStatus.set(null);
  $accountStatusFailed.set(false);
  $accountDialog.set(null);
  $mlxStatus.set(null);
  $jobs.set(null);
  $storeStatus.set(null);
});

// The section's standing explanation, asserted byte for byte.
const SINGLE_SOURCE_NOTE =
  "AnyMatter works with a single mail source; choosing another replaces it, and the derived data is reset";

function armReset() {
  fireEvent.click(screen.getByRole("button", { name: "Reset…" }));
}

function connectSource() {
  mockCommands(() => null);
  $accountStatus.set(mboxAccount("Archive"));
  $mlxStatus.set(readyStatus);
  $jobs.set(jobsStatus());
  $storeStatus.set(storeStatus());
}

describe("SettingsView", () => {
  it("renders the two actions with one-line descriptions", () => {
    mockCommands(() => null);
    render(<SettingsView />);

    expect(screen.getByText("Reset local data")).toBeDefined();
    expect(screen.getByText(/Wipes the imported archive/)).toBeDefined();
    expect(screen.getByRole("button", { name: "Quit AnyMatter" })).toBeDefined();
    expect(screen.getByText(/stop the local model/)).toBeDefined();
  });

  it("reset requires the confirm step; Cancel reverts without invoking", () => {
    const calls = mockCommands(() => null);
    render(<SettingsView />);

    armReset();
    expect(screen.getByText("Wipe archive and ledger?")).toBeDefined();
    expect(calls).not.toContain(COMMANDS.storeReset);

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByText("Reset local data")).toBeDefined();
    expect(calls).not.toContain(COMMANDS.storeReset);
  });

  it("focus lands on Cancel when the confirm row opens", () => {
    mockCommands(() => null);
    render(<SettingsView />);

    armReset();

    expect(
      screen.getByRole("button", { name: "Cancel" }).matches(":focus"),
    ).toBe(true);
  });

  it("Escape cancels the armed confirm without invoking", () => {
    const calls = mockCommands(() => null);
    render(<SettingsView />);
    armReset();

    fireEvent.keyDown(document, { key: "Escape" });

    expect(screen.getByText("Reset local data")).toBeDefined();
    expect(calls).not.toContain(COMMANDS.storeReset);
  });

  it("Confirm invokes store_reset and rearms to the plain row on success", async () => {
    const calls = mockCommands((cmd) =>
      cmd === COMMANDS.storeReset ? Promise.resolve(null) : null,
    );
    render(<SettingsView />);
    armReset();

    fireEvent.click(screen.getByRole("button", { name: "Confirm" }));

    await waitFor(() => {
      expect(calls).toContain(COMMANDS.storeReset);
    });
    expect(await screen.findByRole("button", { name: "Reset…" })).toBeDefined();
  });

  it("renders the fixed error text as an alert when reset rejects", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.storeReset ? Promise.reject(new Error("boom")) : null,
    );
    render(<SettingsView />);
    armReset();

    fireEvent.click(screen.getByRole("button", { name: "Confirm" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe("Reset failed");
  });

  it("invokes quit from its button", () => {
    const calls = mockCommands(() => null);
    render(<SettingsView />);

    fireEvent.click(screen.getByRole("button", { name: "Quit AnyMatter" }));

    expect(calls).toContain(COMMANDS.quit);
  });
});

describe("mail source section", () => {
  it("renders above Reset local data", () => {
    connectSource();
    render(<SettingsView />);

    const mailTitle = screen.getByText("Mail source");
    const resetTitle = screen.getByText("Reset local data");
    expect(
      mailTitle.compareDocumentPosition(resetTitle) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it("shows the connected source, its message count, and the last status", () => {
    connectSource();
    render(<SettingsView />);

    expect(screen.getByText("Archive - 12,400 messages")).toBeDefined();
    expect(screen.getByText("Up to date")).toBeDefined();
    expect(screen.queryByText("No mail source yet.")).toBeNull();
    expect(screen.getByText(SINGLE_SOURCE_NOTE)).toBeDefined();
    expect(
      screen.getByRole("button", { name: "Replace source…" }),
    ).toBeDefined();
  });

  it("shows the derived address as its own line between the title and the source info", () => {
    connectSource();
    $accountStatus.set(
      mboxAccount("Archive.mbox", {
        source: {
          kind: "mbox",
          label: "Archive.mbox",
          address: "sarah.chen@northlightstudio.example",
        },
      }),
    );
    render(<SettingsView />);

    const title = screen.getByText("Mail source");
    const address = screen.getByText("sarah.chen@northlightstudio.example");
    const sourceInfo = screen.getByText("Archive.mbox - 12,400 messages");
    expect(title.compareDocumentPosition(address) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(
      address.compareDocumentPosition(sourceInfo) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(address.textContent).toBe("sarah.chen@northlightstudio.example");
  });

  it("shows no address line when no address was derived — the source info keeps the label", () => {
    connectSource();
    render(<SettingsView />);

    expect(
      screen.queryByText("sarah.chen@northlightstudio.example"),
    ).toBeNull();
    expect(screen.getByText("Archive - 12,400 messages")).toBeDefined();
  });

  it("narrates a running job through the popover status selection", () => {
    connectSource();
    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed: 3000,
          total: 31000,
          updatedAtUnixMs: 1,
        },
      }),
    );
    render(<SettingsView />);

    expect(screen.getByText("Reading 3,000 of 31,000")).toBeDefined();
    expect(screen.queryByText(/estimating/)).toBeNull();
    expect(screen.queryByText("Up to date")).toBeNull();
  });

  it("carries the single-source note verbatim", () => {
    connectSource();
    render(<SettingsView />);

    expect(screen.getByText(SINGLE_SOURCE_NOTE)).toBeDefined();
  });

  it("Replace source… opens the add-account dialog in switcher mode", async () => {
    connectSource();
    render(<SettingsView />);

    fireEvent.click(screen.getByRole("button", { name: "Replace source…" }));

    expect($accountDialog.get()).toEqual({ mode: "switcher" });
    expect(await screen.findByRole("dialog")).toBeDefined();
    expect(screen.getByText("Connection")).toBeDefined();
    // Switcher mode stays closable — the user can back out.
    expect(screen.getByRole("button", { name: "Close" })).toBeDefined();
  });

  it("shows the no-source line when nothing is connected", () => {
    mockCommands(() => null);
    $accountStatus.set(noSourceAccount());
    render(<SettingsView />);

    expect(screen.getByText("No mail source yet.")).toBeDefined();
    expect(screen.queryByText(/messages/)).toBeNull();
    expect(screen.getByText(SINGLE_SOURCE_NOTE)).toBeDefined();
  });

  it("Add source… opens a closable add-account dialog — the user can back out of Settings", async () => {
    mockCommands(() => null);
    $accountStatus.set(noSourceAccount());
    render(<SettingsView />);

    fireEvent.click(screen.getByRole("button", { name: "Add source…" }));

    expect($accountDialog.get()).toEqual({ mode: "settings" });
    expect(
      await screen.findByRole("dialog", { name: "Connect a .mbox file" }),
    ).toBeDefined();
    // An explicit open from Settings is never a trap: the close
    // button is there, unlike the main window's first-run blocker.
    expect(screen.getByRole("button", { name: "Close" })).toBeDefined();
  });

  it("offers no action while the source status is still unknown", () => {
    mockCommands(() => null);
    render(<SettingsView />);

    expect(screen.getByText("Checking the mail source…")).toBeDefined();
    expect(screen.queryByRole("button", { name: "Replace source…" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Add source…" })).toBeNull();
  });
});
