import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import MainPanel from "./MainPanel";
import { selectPill } from "./StatusPill";
import { EVENTS } from "../ipc";
import { $mlxStatus, type MlxStatus } from "../mlx/store";
import { readyStatus } from "../mlx/fixtures";
import { $detectStatus } from "../detect/store";
import { EXPECTED_LABEL, watchingDetect } from "../detect/fixtures";
import { $storeStatus, type StoreStatus } from "../store/store";
import { storeStatus } from "../store/fixtures";
import { jobsStatus } from "../jobs/fixtures";
import { $openMenu } from "./menus";
import { mockCommands } from "../../testing/mock-commands";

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
  mockCommands(() => null);
}

describe("MainPanel composition", () => {
  it("renders toolbar, sidebar, and the Ask view from the shared atoms", () => {
    setup();
    $mlxStatus.set(readyStatus);
    render(<MainPanel />);

    expect(screen.getByText("AnyMatter")).toBeDefined();
    for (const label of ["Briefing", "Senders", "Search", "Ask", "Settings"]) {
      expect(screen.getByRole("button", { name: label })).toBeDefined();
    }
    expect(screen.getByText("Ask me anything.")).toBeDefined();
    expect(screen.getByRole("textbox")).toBeDefined();
  });

  it("keeps the toolbar to the title, status pill, and settings gear", () => {
    setup();
    $mlxStatus.set(readyStatus);
    const { container } = render(<MainPanel />);

    const toolbar = container.querySelector(".toolbar") as HTMLElement;
    const buttons = within(toolbar).getAllByRole("button");
    expect(buttons.map((b) => b.getAttribute("aria-label"))).toEqual([
      "Status",
      "Open settings",
    ]);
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
});

describe("MainPanel settings", () => {
  it("opens the settings view from the sidebar", () => {
    setup();
    render(<MainPanel />);

    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(screen.getByText("Reset local data")).toBeDefined();
    expect(screen.getByRole("button", { name: "Toggle overlay" })).toBeDefined();
    expect(screen.getByRole("button", { name: "Quit AnyMatter" })).toBeDefined();
    expect(screen.queryByText("Ask me anything.")).toBeNull();
  });

  it("opens the settings view from the toolbar gear", () => {
    setup();
    render(<MainPanel />);

    const gear = screen.getByRole("button", { name: "Open settings" });
    fireEvent.click(gear);
    expect(screen.getByText("Reset local data")).toBeDefined();
    expect(gear.className).toContain("active");
  });

  it("switches to the settings view on the settings://open event", async () => {
    // mockCommands runs with shouldMockEvents: true — listen()
    // registers on the mocks' in-memory event bus and emit()
    // dispatches to it.
    setup();
    $mlxStatus.set(readyStatus);
    render(<MainPanel />);

    expect(screen.queryByText("Reset local data")).toBeNull();
    await act(async () => {
      await emit(EVENTS.settingsOpen, null);
    });
    expect(screen.getByText("Reset local data")).toBeDefined();
    expect(screen.getByRole("button", { name: "Settings" }).className).toContain("active");
  });
});

describe("MainPanel navigation", () => {
  it("swaps views from the sidebar", () => {
    setup();
    $mlxStatus.set(readyStatus);
    render(<MainPanel />);

    fireEvent.click(screen.getByRole("button", { name: "Search" }));
    expect(screen.getByLabelText("Search mail")).toBeDefined();
    expect(screen.queryByText("Ask me anything.")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Briefing" }));
    expect(screen.getByText("Briefing is coming next")).toBeDefined();
    expect(screen.queryByRole("textbox")).toBeNull();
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
