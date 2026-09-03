import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import SettingsView from "./SettingsView";
import { COMMANDS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";

afterEach(() => {
  cleanup();
  clearMocks();
});

function armReset() {
  fireEvent.click(screen.getByRole("button", { name: "Reset…" }));
}

describe("SettingsView", () => {
  it("renders the three actions with one-line descriptions", () => {
    mockCommands(() => null);
    render(<SettingsView />);

    expect(screen.getByText("Reset local data")).toBeDefined();
    expect(screen.getByText(/re-syncs from your mail client/)).toBeDefined();
    expect(screen.getByRole("button", { name: "Toggle overlay" })).toBeDefined();
    expect(screen.getByRole("button", { name: "Quit AnyMatter" })).toBeDefined();
    expect(screen.getByText(/floats above your mail client/)).toBeDefined();
    expect(screen.getByText(/stop the local model/)).toBeDefined();
  });

  it("reset requires the confirm step; Cancel reverts without invoking", () => {
    const calls = mockCommands(() => null);
    render(<SettingsView />);

    armReset();
    expect(screen.getByText("Wipe mirror and ledger?")).toBeDefined();
    expect(calls).not.toContain(COMMANDS.storeReset);

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByText("Reset local data")).toBeDefined();
    expect(calls).not.toContain(COMMANDS.storeReset);
  });

  it("focus lands on Cancel when the confirm row opens", () => {
    mockCommands(() => null);
    render(<SettingsView />);

    armReset();

    expect(screen.getByRole("button", { name: "Cancel" })).toBe(
      document.activeElement,
    );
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

    await waitFor(() => expect(calls).toContain(COMMANDS.storeReset));
    expect(await screen.findByRole("button", { name: "Reset…" })).toBeDefined();
  });

  it("renders the fixed error text as an alert when reset rejects", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.storeReset ? Promise.reject("boom") : null,
    );
    render(<SettingsView />);
    armReset();

    fireEvent.click(screen.getByRole("button", { name: "Confirm" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe("Reset failed");
  });

  it("invokes overlay_toggle and quit from their buttons", () => {
    const calls = mockCommands(() => null);
    render(<SettingsView />);

    fireEvent.click(screen.getByRole("button", { name: "Toggle overlay" }));
    fireEvent.click(screen.getByRole("button", { name: "Quit AnyMatter" }));

    expect(calls).toContain(COMMANDS.overlayToggle);
    expect(calls).toContain(COMMANDS.quit);
  });
});
