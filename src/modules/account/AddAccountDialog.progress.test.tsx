import { describe, expect, it, vi } from "vitest";
import { act, render, screen } from "@testing-library/react";
import { emit } from "@tauri-apps/api/event";
import AddAccountDialog from "./AddAccountDialog";
import { ACCESS_POLL_INTERVAL_MS } from "./useAddAccountFlow";
import { EVENTS } from "../ipc";
import {
  DRAG_INSIDE,
  appleStatus,
  chooseSource,
  dropFile,
  loggingHandler,
  setupDialogTest,
  stubDropZoneRect,
  withBasename,
} from "./dialog-test-helpers";
import { mockCommands } from "../../testing/mock-commands";
import type { AccountStatus } from "./ipc";
import { $jobs } from "../jobs/store";
import { jobsStatus } from "../jobs/fixtures";
import { $mlxStatus } from "../mlx/store";
import { readyStatus } from "../mlx/fixtures";

setupDialogTest();

describe("import progress subscription", () => {
  it("renders the pre-count progress event emitted synchronously after the invoke", async () => {
    mockCommands(
      loggingHandler(
        [],
        withBasename({
          account_import_mbox: () => {
            void emit(EVENTS.accountProgress, {
              phase: "importing",
              done: 0,
              total: 2000,
            });
            return new Promise<AccountStatus>(() => {});
          },
        }),
      ),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);
    stubDropZoneRect();

    await act(async () => {
      dropFile(["/Users/x/Mail/Archive.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("Importing Archive.mbox")).toBeDefined();
    expect(screen.getByText("0 of 2,000 messages")).toBeDefined();
  });

  it("ignores importing payloads that carry no counters", async () => {
    mockCommands(
      loggingHandler(
        [],
        withBasename({
          account_import_mbox: () => new Promise<AccountStatus>(() => {}),
        }),
      ),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);
    stubDropZoneRect();
    await act(async () => {
      dropFile(["/Users/x/Mail/Archive.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    await act(async () => {
      void emit(EVENTS.accountProgress, { phase: "importing" });
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("0 of 0 messages")).toBeDefined();
  });
});

describe("close condition", () => {
  it("does not close while the mirror pass is still running", async () => {
    mockCommands(
      loggingHandler([], {
        account_check_access: () => ({ access: "granted" }),
        account_choose_apple_mail: () => appleStatus,
      }),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/Apple Mail/);

    expect(screen.getByText("Reading Apple Mail")).toBeDefined();
    $mlxStatus.set(readyStatus);
    await act(async () => {
      $jobs.set(
        jobsStatus({ mirror_sync: { phase: "running", processed: 3, total: 100, updatedAtUnixMs: 1 } }),
      );
      await vi.advanceTimersByTimeAsync(ACCESS_POLL_INTERVAL_MS * 2);
    });
    expect(screen.getByText("Reading Apple Mail")).toBeDefined();
    expect(screen.queryByText("Connected")).toBeNull();
  });
});
