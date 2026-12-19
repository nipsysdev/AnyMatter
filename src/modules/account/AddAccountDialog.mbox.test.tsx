import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { emit } from "@tauri-apps/api/event";
import AddAccountDialog from "./AddAccountDialog";
import { CONNECTED_SCREEN_MS } from "./useAddAccountFlow";
import { EVENTS } from "../ipc";
import {
  DRAG_INSIDE,
  DRAG_OUTSIDE,
  DROP_ZONE_LABEL,
  dropFile,
  accountStatusFixture,
  flush,
  InvokeLog,
  loggingHandler,
  chooseSource,
  stubDropZoneRect,
  setupDialogTest,
  withBasename,
} from "./dialog-test-helpers";
import { mockCommands } from "../../testing/mock-commands";
import type { AccountStatus } from "./ipc";

setupDialogTest();

describe("mbox path", () => {
  it("imports the dropped .mbox and closes once the import completes", async () => {
    const log: InvokeLog[] = [];
    let resolveImport: (status: AccountStatus) => void = () => {};
    mockCommands(
      loggingHandler(
        log,
        withBasename({
          account_import_mbox: () =>
            new Promise<AccountStatus>((resolve) => {
              resolveImport = (status) => {
                void emit(EVENTS.accountProgress, { phase: "importing", done: 400, total: 2000 });
                resolve(status);
              };
            }),
        }),
      ),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);

    expect(
      screen.getByRole("button", { name: "Drop your .mbox file or exported mailbox here" }),
    ).toBeDefined();
    stubDropZoneRect();
    await act(async () => {
      dropFile(["/Users/x/Mail/Archive.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(log.some((call) => call.cmd === "account_import_mbox")).toBe(true);
    expect(screen.getByText("Importing Archive.mbox")).toBeDefined();

    await act(async () => {
      void emit(EVENTS.accountProgress, { phase: "importing", done: 400, total: 2000 });
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByText("400 of 2,000 messages")).toBeDefined();

    await act(async () => {
      resolveImport(accountStatusFixture("mbox"));
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("Connected")).toBeDefined();
    await flush(CONNECTED_SCREEN_MS);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("accepts an exported Apple Mail mailbox dropped as a .mbox folder", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(
        log,
        withBasename({
          account_import_mbox: () => new Promise<AccountStatus>(() => {}),
        }),
      ),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);

    stubDropZoneRect();
    await act(async () => {
      dropFile(["/Users/x/Mail/Export.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    const importCall = log.find((call) => call.cmd === "account_import_mbox");
    expect(importCall).toBeDefined();
    expect(
      (importCall?.payload as { path: string }).path,
    ).toBe("/Users/x/Mail/Export.mbox");
    expect(screen.getByText("Importing Export.mbox")).toBeDefined();
  });

  it("rejects a folder that is not a .mbox export with an inline message and never calls the backend", async () => {
    const log: InvokeLog[] = [];
    mockCommands(loggingHandler(log, {}));
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);

    stubDropZoneRect();
    await act(async () => {
      dropFile(["/Users/x/Notes"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText(/That's not a \.mbox file/)).toBeDefined();
    expect(log.some((call) => call.cmd === "account_import_mbox")).toBe(false);
  });

  it("rejects a non-mbox drop with an inline message and never calls the backend", async () => {
    const log: InvokeLog[] = [];
    mockCommands(loggingHandler(log, {}));
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);

    stubDropZoneRect();
    await act(async () => {
      dropFile(["/Users/x/notes.txt"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText(/That's not a \.mbox file/)).toBeDefined();
    expect(log.some((call) => call.cmd === "account_import_mbox")).toBe(false);
    expect(screen.getByRole("dialog")).toBeDefined();
  });

  it("rejects a multi-file drop", async () => {
    const log: InvokeLog[] = [];
    mockCommands(loggingHandler(log, {}));
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);

    stubDropZoneRect();
    await act(async () => {
      dropFile(["/a.mbox", "/b.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("Choose one file at a time.")).toBeDefined();
    expect(log.some((call) => call.cmd === "account_import_mbox")).toBe(false);
  });
});

describe("drop zone hit-test", () => {
  it("highlights only while the drag is over the zone", async () => {
    mockCommands(loggingHandler([], {}));
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);
    stubDropZoneRect();
    const zone = () =>
      screen.getByRole("button", { name: DROP_ZONE_LABEL });

    await act(async () => {
      void emit("tauri://drag-enter", {
        paths: ["/Users/x/Mail/Archive.mbox"],
        position: DRAG_OUTSIDE,
      });
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(zone().dataset.dragOver).toBeUndefined();

    await act(async () => {
      void emit("tauri://drag-over", { position: DRAG_INSIDE });
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(zone().dataset.dragOver).toBe("true");

    await act(async () => {
      void emit("tauri://drag-over", { position: DRAG_OUTSIDE });
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(zone().dataset.dragOver).toBeUndefined();
  });

  it("ignores a drop outside the zone without calling the backend", async () => {
    const log: InvokeLog[] = [];
    mockCommands(loggingHandler(log, {}));
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);
    stubDropZoneRect();

    await act(async () => {
      dropFile(["/Users/x/Mail/Archive.mbox"], DRAG_OUTSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(log.some((call) => call.cmd === "account_import_mbox")).toBe(false);
    expect(screen.queryByText(/That's not a \.mbox file/)).toBeNull();
    expect(
      screen.getByRole("button", { name: DROP_ZONE_LABEL }),
    ).toBeDefined();
  });
});

describe("drop zone guards", () => {
  it("ignores a second drop while the first import is in flight", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(
        log,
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
      dropFile(["/Users/x/Mail/Export.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(
      log.filter((call) => call.cmd === "account_import_mbox"),
    ).toHaveLength(1);
    expect(screen.getByText("Importing Archive.mbox")).toBeDefined();
    expect(screen.queryByText("Importing Export.mbox")).toBeNull();
  });

  it("accepts a new drop after a failed import returns to the zone", async () => {
    const log: InvokeLog[] = [];
    let failImport = true;
    mockCommands(
      loggingHandler(
        log,
        withBasename({
          account_import_mbox: () => {
            if (failImport) throw new Error("import_no_messages");
            return accountStatusFixture("mbox");
          },
        }),
      ),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);
    stubDropZoneRect();

    await act(async () => {
      dropFile(["/Users/x/Empty.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByText("That file contains no messages.")).toBeDefined();

    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await flush();
    stubDropZoneRect();

    failImport = false;
    await act(async () => {
      dropFile(["/Users/x/Mail/Archive.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(
      log.filter((call) => call.cmd === "account_import_mbox"),
    ).toHaveLength(2);
    expect(screen.getByText("Connected")).toBeDefined();
  });

  it("clears the previous rejection when a new drag enters the zone", async () => {
    mockCommands(loggingHandler([], {}));
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);
    stubDropZoneRect();

    await act(async () => {
      dropFile(["/Users/x/notes.txt"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByText(/That's not a \.mbox file/)).toBeDefined();

    await act(async () => {
      void emit("tauri://drag-enter", {
        paths: ["/Users/x/Mail/Archive.mbox"],
        position: DRAG_INSIDE,
      });
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.queryByText(/That's not a \.mbox file/)).toBeNull();
  });
});
