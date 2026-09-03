import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import SettingsMenu from "./SettingsMenu";
import { COMMANDS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";
import { storeStatus } from "../store/fixtures";
import { $openMenu } from "./menus";

beforeEach(() => {
  $openMenu.set(null);
});

afterEach(() => {
  cleanup();
  clearMocks();
});

function openMenu() {
  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
}

function armReset() {
  fireEvent.click(screen.getByRole("button", { name: "Reset local data" }));
}

describe("SettingsMenu", () => {
  it("toggles the menu from the gear", () => {
    mockCommands(() => null);
    render(<SettingsMenu />);

    expect(screen.queryByText("Toggle overlay")).toBeNull();
    openMenu();
    expect(screen.getByText("Toggle overlay")).toBeDefined();
    openMenu();
    expect(screen.queryByText("Toggle overlay")).toBeNull();
  });

  it("closes on Escape and on an outside pointerdown", () => {
    mockCommands(() => null);
    render(
      <>
        <SettingsMenu />
        <button>outside</button>
      </>
    );

    openMenu();
    expect(screen.getByText("Toggle overlay")).toBeDefined();
    fireEvent.keyDown(document, { key: "Escape" });
    expect(screen.queryByText("Toggle overlay")).toBeNull();

    openMenu();
    fireEvent.pointerDown(screen.getByText("outside"));
    expect(screen.queryByText("Toggle overlay")).toBeNull();
  });

  it("reset requires the confirm step; Cancel reverts without invoking", () => {
    const calls = mockCommands(() => null);
    render(<SettingsMenu />);
    openMenu();

    armReset();
    expect(screen.getByText("Wipe mirror and ledger?")).toBeDefined();
    expect(calls).not.toContain(COMMANDS.storeReset);

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByText("Reset local data")).toBeDefined();
    expect(calls).not.toContain(COMMANDS.storeReset);
  });

  it("Confirm invokes store_reset and rearms to the plain item on success", async () => {
    const calls = mockCommands((cmd) =>
      cmd === COMMANDS.storeReset
        ? Promise.resolve(storeStatus({ messages: 0 }))
        : null,
    );
    render(<SettingsMenu />);
    openMenu();
    armReset();

    fireEvent.click(screen.getByRole("button", { name: "Confirm" }));

    await waitFor(() => expect(calls).toContain(COMMANDS.storeReset));
    expect(await screen.findByText("Reset local data")).toBeDefined();
  });

  it("renders the fixed error text when reset rejects", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.storeReset ? Promise.reject("boom") : null,
    );
    render(<SettingsMenu />);
    openMenu();
    armReset();

    fireEvent.click(screen.getByRole("button", { name: "Confirm" }));

    expect(await screen.findByText("Reset failed")).toBeDefined();
  });

  it("invokes overlay_toggle and quit from their items", () => {
    const calls = mockCommands(() => null);
    render(<SettingsMenu />);
    openMenu();

    fireEvent.click(screen.getByText("Toggle overlay"));
    fireEvent.click(screen.getByText("Quit AnyMatter"));

    expect(calls).toContain(COMMANDS.overlayToggle);
    expect(calls).toContain(COMMANDS.quit);
  });
});
