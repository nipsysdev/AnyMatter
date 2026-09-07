import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import MainPanel from "./MainPanel";
import { selectPill } from "./StatusPill";
import { $mlxStatus, type MlxStatus } from "../mlx/store";
import { readyStatus } from "../mlx/fixtures";
import { $detectStatus } from "../detect/store";
import { EXPECTED_LABEL, watchingDetect } from "../detect/fixtures";
import { $storeStatus, type StoreStatus } from "../store/store";
import { storeStatus } from "../store/fixtures";
import { jobsStatus } from "../jobs/fixtures";
import { $openMenu } from "./menus";
import { mockCommands } from "../../testing/mock-commands";
import { COMMANDS } from "../ipc";

beforeEach(() => {
  $mlxStatus.set(null);
  $detectStatus.set(null);
  $storeStatus.set(null);
  $openMenu.set(null);
});

afterEach(() => {
  cleanup();
  clearMocks();
});

function setup() {
  mockCommands((cmd) => {
    if (cmd === COMMANDS.briefing) {
      return Promise.resolve({
        since_unix_ms: Date.now() - 3_600_000,
        generated_at_unix_ms: Date.now(),
        people: [],
        automated: [],
      });
    }
    if (cmd === COMMANDS.conversations) {
      return Promise.resolve({ conversations: [] });
    }
    return null;
  });
}

describe("MainPanel composition", () => {
  it("opens on the Briefing view with the full nav sidebar", async () => {
    setup();
    $mlxStatus.set(readyStatus);
    render(<MainPanel />);

    expect(screen.getByText("AnyMatter")).toBeDefined();
    for (const label of ["Briefing", "Conversations", "Search", "Ask"]) {
      expect(screen.getByRole("button", { name: label })).toBeDefined();
    }
    expect(await screen.findByText("Since you last looked")).toBeDefined();
    expect(screen.queryByText(/is coming next/)).toBeNull();
    expect(screen.queryByText("Ask about your mail.")).toBeNull();
  });

  it("keeps the toolbar to the title and status pill — no settings gear", () => {
    setup();
    $mlxStatus.set(readyStatus);
    const { container } = render(<MainPanel />);

    const toolbar = container.querySelector(".toolbar") as HTMLElement;
    const buttons = within(toolbar).getAllByRole("button");
    expect(buttons.map((b) => b.getAttribute("aria-label"))).toEqual(["Status"]);
  });

  it("shows the mirrored message count in the status pill once ready", () => {
    setup();
    $mlxStatus.set(readyStatus);
    $storeStatus.set(storeStatus({ messages: 3 }));
    render(<MainPanel />);

    expect(screen.getByText("3 messages")).toBeDefined();
  });

  it("hosts the status rows behind the pill", () => {
    setup();
    $mlxStatus.set(readyStatus);
    $detectStatus.set(watchingDetect());
    render(<MainPanel />);

    fireEvent.click(screen.getByRole("button", { name: "Status" }));
    expect(screen.getByText(EXPECTED_LABEL)).toBeDefined();
  });
  it("keeps Settings out of the sidebar — it lives in the menu bar's own window", () => {
    setup();
    render(<MainPanel />);

    expect(screen.queryByRole("button", { name: "Settings" })).toBeNull();
  });

  it("renders reserved future views as disabled, non-interactive slots", () => {
    setup();
    render(<MainPanel />);

    for (const label of ["Needs reply", "Action items", "Summaries"]) {
      const button = screen.getByRole("button", { name: label }) as HTMLButtonElement;
      expect(button.disabled).toBe(true);
      expect(button.getAttribute("title")).toBe("Coming later");
    }
  });
});

describe("MainPanel navigation", () => {
  it("swaps views from the sidebar", async () => {
    setup();
    $mlxStatus.set(readyStatus);
    render(<MainPanel />);

    fireEvent.click(screen.getByRole("button", { name: "Search" }));
    expect(screen.getByLabelText("Search mail")).toBeDefined();
    expect(screen.queryByText("Since you last looked")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Conversations" }));
    expect(await screen.findByText("No active conversations.")).toBeDefined();

    fireEvent.click(screen.getByRole("button", { name: "Briefing" }));
    expect(await screen.findByText("Since you last looked")).toBeDefined();
    expect(screen.queryByRole("textbox")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Ask" }));
    expect(screen.getByText("Ask about your mail.")).toBeDefined();
  });
});

describe("selectPill", () => {
  it("reports the lifecycle state until the model is ready", () => {
    expect(selectPill(null, null, null)).toEqual({ state: "loading", label: "Starting" });
    expect(selectPill({ phase: "failed" } as MlxStatus, null, null)).toEqual({
      state: "failed",
      label: "Error",
    });
  });

  it("prefers the mirrored message count once ready", () => {
    const store = storeStatus({ messages: 11732 });
    expect(selectPill(readyStatus, store, jobsStatus())).toEqual({
      state: "ready",
      label: "11732 messages",
    });
  });

  it("falls back to Ready with no mirrored messages", () => {
    const empty: StoreStatus = { ...storeStatus(), messages: 0 };
    expect(selectPill(readyStatus, empty, jobsStatus())).toEqual({
      state: "ready",
      label: "Ready",
    });
    expect(selectPill(readyStatus, null, null)).toEqual({ state: "ready", label: "Ready" });
  });

  it("tints the pill as failed while a job or the store records an error", () => {
    expect(
      selectPill(
        readyStatus,
        storeStatus({ messages: 5 }),
        jobsStatus({ mirror_sync: { phase: "error" } }),
      ),
    ).toEqual({ state: "failed", label: "Sync error" });
    expect(
      selectPill(readyStatus, storeStatus({ messages: 5, lastSyncError: "boom" }), jobsStatus()),
    ).toEqual({ state: "failed", label: "Sync error" });
    expect(
      selectPill(readyStatus, storeStatus({ messages: 5, lastError: "boom" }), jobsStatus()),
    ).toEqual({ state: "failed", label: "Sync error" });
  });
});
