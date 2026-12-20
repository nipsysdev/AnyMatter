import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { emit } from "@tauri-apps/api/event";
import AddAccountDialog from "./AddAccountDialog";
import { CONNECTED_SCREEN_MS } from "./useAddAccountFlow";
import {
  archiveStatus,
  DRAG_INSIDE,
  dropFile,
  flush,
  freshStatus,
  InvokeLog,
  loggingHandler,
  setupDialogTest,
  stubDropZoneRect,
  withBasename,
} from "./dialog-test-helpers";
import { mockCommands } from "../../testing/mock-commands";
import { $accountStatus } from "./store";
import { initJobs } from "../jobs/store";
import { jobsStatus } from "../jobs/fixtures";
import { EVENTS } from "../ipc";
import type { AccountStatus } from "./ipc";

setupDialogTest();

describe("switcher mode", () => {
  it("is closable and keeps the connection rows reachable", () => {
    mockCommands(() => null);
    $accountStatus.set(archiveStatus);
    render(<AddAccountDialog mode="switcher" />);

    expect(screen.getByRole("button", { name: "Close" })).toBeDefined();
    expect(screen.getByText("Connection")).toBeDefined();
  });

  it("confirms the swap with the wipe wording, clears, then imports the new file", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(
        log,
        withBasename({
          account_clear: () => freshStatus,
          account_import_mbox: () => new Promise<AccountStatus>(() => {}),
        }),
      ),
    );
    $accountStatus.set(archiveStatus);
    render(<AddAccountDialog mode="switcher" />);
    await flush();
    stubDropZoneRect();

    await act(async () => {
      dropFile(["/Users/x/Mail/Archive.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText(/Everything AnyMatter holds goes/)).toBeDefined();
    expect(screen.getByRole("button", { name: "Cancel" })).toBeDefined();

    fireEvent.click(screen.getByRole("button", { name: "Replace and wipe" }));
    await flush();

    expect(log.some((call) => call.cmd === "account_clear")).toBe(true);
    expect(log.some((call) => call.cmd === "account_import_mbox")).toBe(true);
    expect(screen.getByText("Importing Archive.mbox")).toBeDefined();
  });

  it("cancel keeps the current source and returns to the drop zone", async () => {
    const log: InvokeLog[] = [];
    mockCommands(loggingHandler(log, {}));
    $accountStatus.set(archiveStatus);
    render(<AddAccountDialog mode="switcher" />);
    await flush();
    stubDropZoneRect();

    await act(async () => {
      dropFile(["/Users/x/Mail/Archive.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    expect(log.some((call) => call.cmd === "account_clear")).toBe(false);
    expect(
      screen.getByRole("button", {
        name: "Drop your .mbox file or exported mailbox here",
      }),
    ).toBeDefined();
  });

  it("never closes from the previous account's stale job state across a swap", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(
        log,
        withBasename({
          jobs_status: () => jobsStatus(),
          // The backend answers the clear only after emitting the
          // jobs://status reset; the real listener (initJobs) carries
          // it into the atom.
          account_clear: () => {
            void emit(EVENTS.jobsStatus, jobsStatus());
            return freshStatus;
          },
          account_import_mbox: () => new Promise<AccountStatus>(() => {}),
        }),
      ),
    );
    initJobs();
    // The old account's finished index is still in the store when the
    // swap starts — it must not close the dialog before the new
    // source's own import completes.
    $accountStatus.set(archiveStatus);
    render(<AddAccountDialog mode="switcher" />);
    await flush();
    stubDropZoneRect();

    await act(async () => {
      dropFile(["/Users/x/Mail/Archive.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });
    fireEvent.click(screen.getByRole("button", { name: "Replace and wipe" }));
    await flush();

    expect(log.some((call) => call.cmd === "account_clear")).toBe(true);
    expect(screen.getByText("Importing Archive.mbox")).toBeDefined();
    expect(screen.queryByText("Connected")).toBeNull();

    await flush(CONNECTED_SCREEN_MS);
    expect(screen.getByRole("dialog")).toBeDefined();
    expect(screen.queryByText("Connected")).toBeNull();
  });
});
