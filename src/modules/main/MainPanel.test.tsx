import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { fireEvent, render, screen, within } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import MainPanel from "./MainPanel";
import { selectHandleState } from "./SourceHandle";
import { $accountStatus, $accountDialog } from "../account/store";
import type { AccountStatus } from "../account/ipc";
import { $mlxStatus, type MlxStatus } from "../mlx/store";
import { readyStatus } from "../mlx/fixtures";
import { $storeStatus } from "../store/store";
import { storeStatus } from "../store/fixtures";
import { jobsStatus } from "../jobs/fixtures";
import { $jobs } from "../jobs/store";
import { $ingestStatus } from "../ingest/store";
import { readingIngest } from "../ingest/fixtures";
import { mockCommands } from "../../testing/mock-commands";

function appleAccount(): AccountStatus {
  return {
    source: { kind: "apple", label: "Apple Mail" },
    messageCount: 12400,
    access: "granted",
    mirrorPhase: "reading",
    extraction: null,
    embedding: null,
  };
}

function noSourceAccount(): AccountStatus {
  return { ...appleAccount(), source: null, messageCount: 0 };
}

beforeEach(() => {
  $mlxStatus.set(null);
  $storeStatus.set(null);
  $jobs.set(null);
  $ingestStatus.set(null);
  $accountStatus.set(null);
  $accountDialog.set(null);
});

afterEach(() => {
  clearMocks();
});

function setup(account: AccountStatus | null = appleAccount()) {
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
    expect(buttons.map((b) => b.textContent)).toEqual(["Apple Mail - 12,400 messages"]);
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
    setup(noSourceAccount());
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

describe("selectHandleState", () => {
  const account = appleAccount();
  const readyJobs = jobsStatus();

  it("shows nothing while the account is unknown or absent — the dialog owns that state", () => {
    expect(selectHandleState(null, null, null, null, null)).toBeNull();
    expect(selectHandleState({ ...account, source: null }, null, null, null, null)).toBeNull();
  });

  it("reports the lifecycle state until the model is ready", () => {
    expect(selectHandleState(account, null, null, null, null)).toEqual({
      label: "Apple Mail - 12,400 messages",
      trailing: "Starting...",
    });
    expect(selectHandleState(account, null, { phase: "failed" } as MlxStatus, null, null)).toEqual({
      label: "Apple Mail - 12,400 messages",
      trailing: "Model error - open for details",
    });
  });

  it("shows the mirrored message count on the handle", () => {
    expect(selectHandleState(account, readingIngest({ messageCount: 12400 }), readyStatus, storeStatus(), readyJobs)).toEqual({
      label: "Apple Mail - 12,400 messages",
      trailing: null,
    });
  });

  it("surfaces sync errors as state text instead of a tinted dot", () => {
    expect(
      selectHandleState(
        account,
        readingIngest({ messageCount: 5 }),
        readyStatus,
        storeStatus({ messages: 5 }),
        jobsStatus({ mirror_sync: { phase: "error" } }),
      ),
    ).toEqual({
      label: "Apple Mail - 5 messages",
      trailing: "Sync error - open for details",
    });
    expect(
      selectHandleState(
        account,
        readingIngest({ messageCount: 5 }),
        readyStatus,
        storeStatus({ messages: 5, lastSyncError: "boom" }),
        readyJobs,
      ),
    ).toEqual({
      label: "Apple Mail - 5 messages",
      trailing: "Sync error - open for details",
    });
    expect(
      selectHandleState(
        account,
        readingIngest({ messageCount: 5 }),
        readyStatus,
        storeStatus({ messages: 5, lastError: "boom" }),
        readyJobs,
      ),
    ).toEqual({
      label: "Apple Mail - 5 messages",
      trailing: "Sync error - open for details",
    });
  });

  it("labels an mbox source by its file", () => {
    const mboxAccount: AccountStatus = {
      ...account,
      source: { kind: "mbox", label: "Archive" },
      messageCount: 2000,
    };
    expect(selectHandleState(mboxAccount, null, readyStatus, storeStatus(), readyJobs)).toEqual({
      label: "Archive - 2,000 messages",
      trailing: null,
    });
  });
});
