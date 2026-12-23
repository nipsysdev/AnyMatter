import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import MainPanel from "./MainPanel";
import {
  $accountStatus,
  $accountDialog,
  $accountStatusFailed,
  initAccount,
  STATUS_RETRY_DELAYS_MS,
} from "../account/store";
import { mboxAccount, noSourceAccount } from "../account/fixtures";
import { $mlxStatus } from "../mlx/store";
import { readyStatus } from "../mlx/fixtures";
import { mockCommands } from "../../testing/mock-commands";
import type { AccountStatus } from "../account/ipc";

const OWNER_ADDRESS = "sarah.chen@northlightstudio.example";
const appleStatus = mboxAccount("Archive.mbox", {
  source: { kind: "mbox", label: "Archive.mbox", address: OWNER_ADDRESS },
});
const noSourceStatus = noSourceAccount();

beforeEach(() => {
  // Reset before the mock install, never after it: the dialog's always-on
  // progress subscription unlistens during RTL cleanup, and an unlisten
  // landing on a cleared mock rejects unhandled.
  clearMocks();
  $mlxStatus.set(null);
  $accountStatus.set(null);
  $accountStatusFailed.set(false);
  $accountDialog.set(null);
});

afterEach(() => {
  vi.runOnlyPendingTimers();
  vi.useRealTimers();
});

async function settle(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

function setup(account: AccountStatus | null = appleStatus) {
  vi.useFakeTimers();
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
    expect(buttons.map((button) => button.textContent)).toEqual([OWNER_ADDRESS]);
  });

  it("opens the status popover from the handle instead of the switcher dialog", () => {
    setup();
    $mlxStatus.set(readyStatus);
    render(<MainPanel />);

    fireEvent.click(screen.getByRole("button", { name: OWNER_ADDRESS }));
    expect($accountDialog.get()).toBeNull();
    expect(within(screen.getByRole("dialog")).getByText("Up to date")).toBeDefined();
  });

  it("blocks with the first-run dialog while no source is set, hiding the main panel", () => {
    setup(noSourceStatus);
    const { container } = render(<MainPanel />);

    expect($accountDialog.get()).toEqual({ mode: "first-run" });
    expect(screen.getByRole("dialog", { name: "Connect a .mbox file" })).toBeDefined();
    expect(screen.getByText(/Import a mail archive/)).toBeDefined();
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

describe("MainPanel toolbar chrome", () => {
  // The bar height is a macOS chrome concern, so the assertion stays at
  // stylesheet level: the toolbar must be the platform title-bar height
  // (32px on Tahoe, where the system centers the traffic lights in that
  // band) and keep its 84px left pad clearing the overlaid buttons.
  it("sizes the toolbar to the macOS title-bar height with the traffic-light pad", () => {
    vi.useFakeTimers();
    const css = readFileSync(
      join(process.cwd(), "src", "modules", "main", "MainPanel.css"),
      "utf8",
    );
    const rule = /\.toolbar \{[^}]*\}/.exec(css);
    expect(rule).not.toBeNull();
    const block = rule?.[0] ?? "";
    expect(block).toContain("height: 32px");
    expect(block).toContain("padding: 0 12px 0 84px");
  });
});

describe("fail-closed first run", () => {
  it("retries the status pull with backoff and opens the dialog on its error step once exhausted", async () => {
    let statusCalls = 0;
    mockCommands((cmd) => {
      if (cmd === "account_status") {
        statusCalls += 1;
        throw new Error("store unavailable");
      }
      return null;
    });
    vi.useFakeTimers();
    initAccount();
    render(<MainPanel />);

    await settle(STATUS_RETRY_DELAYS_MS[0] + STATUS_RETRY_DELAYS_MS[1]);
    expect(statusCalls).toBe(3);
    expect(screen.queryByRole("dialog")).toBeNull();

    await settle(STATUS_RETRY_DELAYS_MS[2]);
    await settle(0);
    expect(statusCalls).toBe(4);
    expect(screen.getByRole("dialog")).toBeDefined();
    expect(screen.getByText("Something went wrong.")).toBeDefined();
    expect(
      screen.getByText("The local archive could not be read."),
    ).toBeDefined();
    expect(screen.getByRole("button", { name: "Try again" })).toBeDefined();
  });

  it("Try again re-pulls and closes the dialog once a source exists", async () => {
    let healthy = false;
    mockCommands((cmd) => {
      if (cmd !== "account_status") return null;
      if (!healthy) throw new Error("store unavailable");
      return appleStatus;
    });
    $accountStatusFailed.set(true);
    vi.useFakeTimers();
    render(<MainPanel />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("Something went wrong.")).toBeDefined();
    healthy = true;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.queryByRole("dialog")).toBeNull();
    expect($accountStatusFailed.get()).toBe(false);
  });
});

