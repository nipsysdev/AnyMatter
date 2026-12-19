import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { emit } from "@tauri-apps/api/event";
import AddAccountDialog from "./AddAccountDialog";
import { CONNECTED_SCREEN_MS } from "./useAddAccountFlow";
import {
  appleStatus,
  accountStatusFixture,
  chooseSource,
  flush,
  freshStatus,
  InvokeLog,
  loggingHandler,
  setupDialogTest,
} from "./dialog-test-helpers";
import { mockCommands } from "../../testing/mock-commands";
import { $accountStatus } from "./store";
import { $jobs, initJobs } from "../jobs/store";
import { jobsStatus } from "../jobs/fixtures";
import { $ingestStatus, initIngest } from "../ingest/store";
import { offIngest, readingIngest } from "../ingest/fixtures";
import { EVENTS } from "../ipc";

setupDialogTest();

describe("switcher mode", () => {
  it("is closable and keeps the former pill rows reachable", () => {
    mockCommands(() => null);
    $accountStatus.set(accountStatusFixture("apple"));
    render(<AddAccountDialog mode="switcher" />);

    expect(screen.getByRole("button", { name: "Close" })).toBeDefined();
    expect(screen.getByText("Connection")).toBeDefined();
  });

  it("confirms the swap with the wipe wording, clears, then enters the new source", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(log, {
        account_clear: () => freshStatus,
        account_check_access: () => ({ access: "denied" }),
        account_choose_apple_mail: () => appleStatus,
      }),
    );
    $accountStatus.set(accountStatusFixture("mbox"));
    render(<AddAccountDialog mode="switcher" />);

    await chooseSource(/Apple Mail/);

    expect(screen.getByText(/Everything AnyMatter holds goes/)).toBeDefined();
    expect(screen.getByRole("button", { name: "Cancel" })).toBeDefined();

    fireEvent.click(screen.getByRole("button", { name: "Replace and wipe" }));
    await flush();

    expect(log.some((call) => call.cmd === "account_clear")).toBe(true);
    expect(screen.getByText("AnyMatter would like to read your Mail")).toBeDefined();
  });

  it("closes silently when the current source is chosen again", async () => {
    const log: InvokeLog[] = [];
    mockCommands(loggingHandler(log, {}));
    $accountStatus.set(accountStatusFixture("apple"));
    render(<AddAccountDialog mode="switcher" />);

    await chooseSource(/Apple Mail/);

    expect(screen.queryByRole("dialog")).toBeNull();
    expect(log.some((call) => call.cmd === "account_clear")).toBe(false);
  });

  it("never closes or errors from the previous account's state across a swap", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(log, {
        jobs_status: () => jobsStatus(),
        ingest_status: () => offIngest(),
        // The backend answers the clear only after emitting the
        // jobs://status and ingest://status resets; the real listeners
        // (initJobs/initIngest) carry them into the atoms.
        account_clear: () => {
          void emit(EVENTS.jobsStatus, jobsStatus());
          void emit(EVENTS.ingestStatus, offIngest());
          return freshStatus;
        },
        account_check_access: () => ({ access: "granted" }),
        account_choose_apple_mail: () => appleStatus,
      }),
    );
    initJobs();
    initIngest();
    // The old account's progress is still in the stores when the swap
    // starts — the reset events are what must keep it from closing the
    // dialog or titling an error before the new source's own progress
    // arrives.
    $jobs.set(
      jobsStatus({
        mirror_sync: {
          phase: "done",
          processed: 12400,
          total: 12400,
          updatedAtUnixMs: 1,
        },
      }),
    );
    $ingestStatus.set(
      readingIngest({
        messageCount: 4200,
        mailboxCount: 3,
        conversationCount: 90,
        addressCount: 2,
      }),
    );
    $accountStatus.set(accountStatusFixture("mbox"));
    render(<AddAccountDialog mode="switcher" />);

    await chooseSource(/Apple Mail/);
    fireEvent.click(screen.getByRole("button", { name: "Replace and wipe" }));
    await flush();

    expect(log.some((call) => call.cmd === "account_clear")).toBe(true);
    expect(screen.getByText("Reading Apple Mail")).toBeDefined();
    expect(screen.queryByText("Connected")).toBeNull();

    await flush(CONNECTED_SCREEN_MS);
    expect(screen.getByRole("dialog")).toBeDefined();

    await act(async () => {
      void emit(
        EVENTS.jobsStatus,
        jobsStatus({
          mirror_sync: {
            phase: "done",
            processed: 4200,
            total: 4200,
            updatedAtUnixMs: 2,
          },
        }),
      );
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByText("Connected")).toBeDefined();
  });

  it("the client-side reset alone prevents a false close when the reset events never arrive", async () => {
    mockCommands(
      loggingHandler([], {
        account_clear: () => freshStatus,
        account_check_access: () => ({ access: "granted" }),
        account_choose_apple_mail: () => appleStatus,
      }),
    );
    $jobs.set(
      jobsStatus({
        mirror_sync: {
          phase: "done",
          processed: 12400,
          total: 12400,
          updatedAtUnixMs: 1,
        },
      }),
    );
    $ingestStatus.set(
      readingIngest({
        messageCount: 4200,
        mailboxCount: 3,
        conversationCount: 90,
        addressCount: 2,
      }),
    );
    $accountStatus.set(accountStatusFixture("mbox"));
    render(<AddAccountDialog mode="switcher" />);

    await chooseSource(/Apple Mail/);
    fireEvent.click(screen.getByRole("button", { name: "Replace and wipe" }));
    await flush();

    expect(screen.getByText("Reading Apple Mail")).toBeDefined();
    await flush(CONNECTED_SCREEN_MS);
    expect(screen.getByRole("dialog")).toBeDefined();
    expect(screen.queryByText("Connected")).toBeNull();
  });
});
