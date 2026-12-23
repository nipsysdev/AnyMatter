import { describe, expect, it, vi } from "vitest";
import { act, render, screen } from "@testing-library/react";
import { emit } from "@tauri-apps/api/event";
import AddAccountDialog from "./AddAccountDialog";
import { EVENTS } from "../ipc";
import {
  DRAG_INSIDE,
  dropAndSettle,
  dropFile,
  flush,
  loggingHandler,
  setupDialogTest,
  stubDropZoneRect,
  withBasename,
} from "./dialog-test-helpers";
import { mockCommands } from "../../testing/mock-commands";
import type { AccountStatus } from "./ipc";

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
    await flush();
    await dropAndSettle();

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
    await flush();
    await dropAndSettle();

    await act(async () => {
      void emit(EVENTS.accountProgress, { phase: "importing" });
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("0 of 0 messages")).toBeDefined();
  });

  it("keeps rendering the progress step when a payload carries no counters mid-import", async () => {
    mockCommands(
      loggingHandler(
        [],
        withBasename({
          account_import_mbox: () => new Promise<AccountStatus>(() => {}),
        }),
      ),
    );
    render(<AddAccountDialog mode="first-run" />);
    await flush();
    stubDropZoneRect();
    await act(async () => {
      dropFile(["/Users/x/Mail/Archive.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByText("0 of 0 messages")).toBeDefined();
  });
});
