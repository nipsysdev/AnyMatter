import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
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

describe("MainPanel composition", () => {
  it("renders toolbar, sidebar, and the Ask view from the shared atoms", () => {
    $mlxStatus.set(readyStatus);
    render(<MainPanel />);

    expect(screen.getByText("AnyMatter")).toBeDefined();
    for (const label of ["Briefing", "Senders", "Search", "Ask"]) {
      expect(screen.getByRole("button", { name: label })).toBeDefined();
    }
    expect(screen.getByText("Ask me anything.")).toBeDefined();
    expect(screen.getByRole("textbox")).toBeDefined();
  });

  it("shows the mirrored message count in the status pill once ready", () => {
    $mlxStatus.set(readyStatus);
    $storeStatus.set(storeStatus({ messages: 3 }));
    render(<MainPanel />);

    expect(screen.getByText("3 messages")).toBeDefined();
  });

  it("hosts the status rows behind the pill", () => {
    $mlxStatus.set(readyStatus);
    $detectStatus.set(watchingDetect());
    render(<MainPanel />);

    fireEvent.click(screen.getByRole("button", { name: "Status" }));
    expect(screen.getByText(EXPECTED_LABEL)).toBeDefined();
  });

  it("opening one toolbar menu closes the other", () => {
    $mlxStatus.set(readyStatus);
    $detectStatus.set(watchingDetect());
    render(<MainPanel />);

    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(screen.getByText("Toggle overlay")).toBeDefined();

    fireEvent.click(screen.getByRole("button", { name: "Status" }));
    expect(screen.queryByText("Toggle overlay")).toBeNull();
    expect(screen.getByText(EXPECTED_LABEL)).toBeDefined();
  });

  it("exposes reset, overlay, and quit behind the settings gear", () => {
    render(<MainPanel />);

    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(screen.getByText("Reset local data")).toBeDefined();
    expect(screen.getByText("Toggle overlay")).toBeDefined();
    expect(screen.getByText("Quit AnyMatter")).toBeDefined();
  });
});

describe("MainPanel navigation", () => {
  it("swaps views from the sidebar", () => {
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
