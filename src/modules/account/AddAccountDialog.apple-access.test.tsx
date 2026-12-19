import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import AddAccountDialog from "./AddAccountDialog";
import { ACCESS_POLL_INTERVAL_MS } from "./useAddAccountFlow";
import {
  appleStatus,
  chooseSource,
  flush,
  InvokeLog,
  loggingHandler,
  setupDialogTest,
} from "./dialog-test-helpers";
import { mockCommands } from "../../testing/mock-commands";
import { $ingestStatus } from "../ingest/store";
import {
  errorIngest,
  needsPermissionIngest,
  readingIngest,
  unavailableIngest,
} from "../ingest/fixtures";
import { $jobs } from "../jobs/store";
import { jobsStatus } from "../jobs/fixtures";
import { $mlxStatus } from "../mlx/store";
import { readyStatus } from "../mlx/fixtures";
import { CONNECTED_SCREEN_MS } from "./useAddAccountFlow";

setupDialogTest();

describe("apple path", () => {
  it("goes straight to progress when access is already granted, then closes after the mirror pass", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(log, {
        account_check_access: () => ({ access: "granted" }),
        account_choose_apple_mail: () => appleStatus,
      }),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/Apple Mail/);

    expect(log.some((call) => call.cmd === "account_choose_apple_mail")).toBe(true);
    expect(screen.getByText("Reading Apple Mail")).toBeDefined();
    expect(screen.getByText("Counting your mail...")).toBeDefined();

    $mlxStatus.set(readyStatus);
    await flush();
    await act(async () => {
      $jobs.set(
        jobsStatus({
          mirror_sync: { phase: "done", processed: 12400, total: 12400, updatedAtUnixMs: 1 },
        }),
      );
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("Connected")).toBeDefined();
    expect(screen.queryByText("Reading Apple Mail")).toBeNull();
    await flush(CONNECTED_SCREEN_MS);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("moves to the error step when the first mirror pass fails", async () => {
    mockCommands(
      loggingHandler([], {
        account_check_access: () => ({ access: "granted" }),
        account_choose_apple_mail: () => appleStatus,
      }),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/Apple Mail/);

    expect(screen.getByText("Reading Apple Mail")).toBeDefined();
    await act(async () => {
      $jobs.set(
        jobsStatus({ mirror_sync: { phase: "error", updatedAtUnixMs: 1 } }),
      );
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("Syncing your mail failed. Try again.")).toBeDefined();
    expect(screen.getByRole("button", { name: "Try again" })).toBeDefined();
    expect(screen.getByRole("button", { name: "Back" })).toBeDefined();
    expect(screen.queryByText("Something went wrong.")).toBeNull();
  });

  it.each([
    ["error", "Reading your mail failed. Try again.", () => errorIngest("mailbox vanished")],
    [
      "needs_permission",
      "AnyMatter lost Full Disk Access. Grant it again in System Settings.",
      () => needsPermissionIngest(),
    ],
    [
      "unavailable",
      "Apple Mail isn't available right now. Try again.",
      () => unavailableIngest("mail dir gone"),
    ],
  ])("moves to the error step when ingest reports %s", async (_phase, title, setStatus) => {
    mockCommands(
      loggingHandler([], {
        account_check_access: () => ({ access: "granted" }),
        account_choose_apple_mail: () => appleStatus,
      }),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/Apple Mail/);

    expect(screen.getByText("Reading Apple Mail")).toBeDefined();
    await act(async () => {
      $ingestStatus.set(setStatus());
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText(title)).toBeDefined();
    expect(screen.getByRole("button", { name: "Try again" })).toBeDefined();
    expect(screen.getByRole("button", { name: "Back" })).toBeDefined();
    expect(screen.queryByText("Something went wrong.")).toBeNull();
  });

  it("closes on an empty mailbox: reading with a zero count counts as read", async () => {
    mockCommands(
      loggingHandler([], {
        account_check_access: () => ({ access: "granted" }),
        account_choose_apple_mail: () => appleStatus,
      }),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/Apple Mail/);

    expect(screen.getByText("Reading Apple Mail")).toBeDefined();
    await act(async () => {
      $ingestStatus.set(
        readingIngest({ messageCount: 0, mailboxCount: 0, conversationCount: 0, addressCount: 0 }),
      );
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("Connected")).toBeDefined();
    await flush(CONNECTED_SCREEN_MS);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("stays on the FDA primer while access is denied, then continues on its own once granted", async () => {
    let access = "denied";
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(log, {
        account_check_access: () => ({ access }),
        account_choose_apple_mail: () => appleStatus,
      }),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/Apple Mail/);

    expect(screen.getByText("AnyMatter would like to read your Mail")).toBeDefined();
    expect(screen.getByRole("button", { name: "Open System Settings" })).toBeDefined();
    expect(
      screen.getByText(
        "So that you can search your mail and ask questions about it.",
      ),
    ).toBeDefined();
    expect(
      screen.getByText(
        "Full Disk Access is a broad Mac permission that covers more than Mail. AnyMatter only reads your Mail data, never writes anything, and you can change this later in System Settings.",
      ),
    ).toBeDefined();

    await flush(ACCESS_POLL_INTERVAL_MS);
    const checksAfterOneTick = log.filter((call) => call.cmd === "account_check_access").length;
    expect(checksAfterOneTick).toBeGreaterThanOrEqual(2);
    expect(log.some((call) => call.cmd === "account_choose_apple_mail")).toBe(false);

    access = "granted";
    await flush(ACCESS_POLL_INTERVAL_MS);

    expect(log.some((call) => call.cmd === "account_choose_apple_mail")).toBe(true);
    expect(screen.getByText("Reading Apple Mail")).toBeDefined();
  });

  it("registers the source and deep-links to System Settings from the primer button", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(log, {
        account_check_access: () => ({ access: "denied" }),
        account_choose_apple_mail: () => appleStatus,
        open_full_disk_access_settings: () => null,
      }),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/Apple Mail/);

    expect(screen.getByText("AnyMatter would like to read your Mail")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Open System Settings" }));
    await flush();

    expect(log.some((call) => call.cmd === "account_choose_apple_mail")).toBe(true);
    expect(log.some((call) => call.cmd === "open_full_disk_access_settings")).toBe(true);
    expect(screen.getByRole("button", { name: "Relaunch instead" })).toBeDefined();
  });

  it("reports Apple Mail absence instead of the primer", async () => {
    mockCommands(
      loggingHandler([], {
        account_check_access: () => ({ access: "mail_absent" }),
      }),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/Apple Mail/);

    expect(screen.getByText(/Apple Mail isn't set up on this Mac/)).toBeDefined();
    expect(screen.getByRole("button", { name: "Back" })).toBeDefined();
    expect(screen.getByRole("button", { name: "Try again" })).toBeDefined();
  });
});
