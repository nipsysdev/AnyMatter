import { beforeEach, describe, expect, it } from "vitest";
import { fireEvent, render, screen, within } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import MainPanel from "./MainPanel";
import { $accountStatus, $accountDialog } from "../account/store";
import { appleAccount, noSourceAccount } from "../account/fixtures";
import { $mlxStatus } from "../mlx/store";
import { readyStatus } from "../mlx/fixtures";
import { mockCommands } from "../../testing/mock-commands";
import type { AccountStatus } from "../account/ipc";

const appleStatus = appleAccount();
const noSourceStatus = noSourceAccount();

beforeEach(() => {
  // Reset before the mock install, never after it: the dialog's always-on
  // progress subscription unlistens during RTL cleanup, and an unlisten
  // landing on a cleared mock rejects unhandled.
  clearMocks();
  $mlxStatus.set(null);
  $accountStatus.set(null);
  $accountDialog.set(null);
});

function setup(account: AccountStatus | null = appleStatus) {
  mockCommands(() => null);
  $accountStatus.set(account);
}

describe("MainPanel composition", () => {
  it("renders the ask panel as the window body once the model is ready", () => {
    setup();
    $mlxStatus.set(readyStatus);
    render(<MainPanel />);

    expect(screen.getByText("Ask about your mail.")).toBeDefined();
    expect(screen.getByRole("textbox")).toBeDefined();
    expect(screen.getByRole("button", { name: "Send" })).toBeDefined();
  });

  it("keeps the toolbar to the title and the source handle — no settings gear", () => {
    setup();
    $mlxStatus.set(readyStatus);
    render(<MainPanel />);

    const buttons = within(screen.getByRole("banner")).getAllByRole("button");
    expect(buttons.map((button) => button.textContent)).toEqual(["Apple Mail - 12,400 messages"]);
  });

  it("opens the switcher dialog from the handle", () => {
    setup();
    $mlxStatus.set(readyStatus);
    render(<MainPanel />);

    fireEvent.click(screen.getByRole("button", { name: "Apple Mail - 12,400 messages" }));
    expect($accountDialog.get()).toEqual({ mode: "switcher" });
    expect(screen.getByRole("dialog", { name: "Connect a mail source" })).toBeDefined();
  });

  it("blocks with the first-run dialog while no source is set, hiding the main panel", () => {
    setup(noSourceStatus);
    const { container } = render(<MainPanel />);

    expect($accountDialog.get()).toEqual({ mode: "first-run" });
    expect(screen.getByRole("dialog", { name: "Connect a mail source" })).toBeDefined();
    expect(screen.getByText(/Choose where your mail comes from/)).toBeDefined();
    // container query: the aria-hidden sits on the wrapper the view owns.
    // eslint-disable-next-line testing-library/no-container, testing-library/no-node-access
    expect(container.querySelector(".main")?.getAttribute("aria-hidden")).toBe("true");
  });

  it("keeps Settings out of the main window — it lives in the menu bar's own window", () => {
    setup();
    render(<MainPanel />);

    expect(screen.queryByRole("button", { name: "Settings" })).toBeNull();
  });

  it("leaves no navigation remnants", () => {
    setup();
    $mlxStatus.set(readyStatus);
    render(<MainPanel />);

    expect(screen.queryByRole("navigation")).toBeNull();
    expect(screen.queryByRole("complementary")).toBeNull();
    for (const label of [
      "Briefing",
      "Conversations",
      "Search",
      "Needs reply",
      "Action items",
      "Summaries",
    ]) {
      expect(screen.queryByRole("button", { name: label })).toBeNull();
    }
  });
});

