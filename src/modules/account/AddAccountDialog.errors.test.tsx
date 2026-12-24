import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import AddAccountDialog from "./AddAccountDialog";
import {
  dropFile,
  DRAG_INSIDE,
  flush,
  freshStatus,
  InvokeLog,
  loggingHandler,
  setupDialogTest,
  stubDropZoneRect,
  withBasename,
} from "./dialog-test-helpers";
import { $accountStatusFailed } from "./store";
import { mboxAccount } from "./fixtures";
import { mockCommands } from "../../testing/mock-commands";

setupDialogTest();

describe("mbox import errors", () => {
  it("maps import failures to their copy and recovers through Try again", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(
        log,
        withBasename({
          account_status: () => freshStatus,
          account_import_mbox: () => {
            throw new Error("import_no_messages");
          },
        }),
      ),
    );
    render(<AddAccountDialog mode="first-run" />);
    await flush();

    stubDropZoneRect();
    await act(async () => {
      dropFile(["/Users/x/Empty.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("That file contains no messages.")).toBeDefined();
    expect(screen.queryByText("Something went wrong.")).toBeNull();
    expect(screen.queryByRole("button", { name: "Start over" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await flush();
    expect(
      screen.getByRole("button", { name: "Drop your .mbox file or exported mailbox here" }),
    ).toBeDefined();
  });

  it("shows an unknown rejection as the generic title with a neutral detail", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(
        log,
        withBasename({
          account_import_mbox: () => {
            throw new Error("disk full");
          },
        }),
      ),
    );
    render(<AddAccountDialog mode="first-run" />);
    await flush();

    stubDropZoneRect();
    await act(async () => {
      dropFile(["/Users/x/Archive.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("Something went wrong.")).toBeDefined();
    expect(screen.getByText("An unexpected problem came up. Try again.")).toBeDefined();
    // The backend's own prose never reaches the dialog.
    expect(screen.queryByText("disk full")).toBeNull();
  });

  it.each([
    ["import_not_mbox", "That isn't a mailbox file or an Apple Mail export."],
    ["import_superseded", "The source changed during the import. Try again."],
    ["store_unavailable", "The local archive isn't available. Try again."],
    ["source_store", "The local archive isn't available. Try again."],
    [
      "store_reset_failed",
      "The wipe didn't complete. Nothing was changed. Try again.",
    ],
    ["import_failed", "The import didn't complete. Try again."],
  ])("maps %s to its specific copy without the generic line", async (code, copy) => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(
        log,
        withBasename({
          account_import_mbox: () => {
            throw new Error(code);
          },
        }),
      ),
    );
    render(<AddAccountDialog mode="first-run" />);
    await flush();

    stubDropZoneRect();
    await act(async () => {
      dropFile(["/Users/x/Archive.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText(copy)).toBeDefined();
    expect(screen.queryByText("Something went wrong.")).toBeNull();
    expect(screen.getByRole("button", { name: "Try again" })).toBeDefined();
    expect(screen.getByRole("button", { name: "Back" })).toBeDefined();
  });
});

describe("escape hatch", () => {
  it("offers Start over on source_exists in first-run, confirms, then wipes back to the choose step", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(
        log,
        withBasename({
          account_import_mbox: () => {
            throw new Error("source_exists");
          },
          account_status: () => mboxAccount("Archive"),
          account_clear: () => freshStatus,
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

    expect(screen.getByText("Another source is already active.")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Start over" }));
    await flush();

    // A source stands behind Start over, so the wipe waits behind the
    // same confirmation the switcher shows.
    expect(log.some((call) => call.cmd === "account_clear")).toBe(false);
    expect(screen.getByText(/Everything AnyMatter holds goes/)).toBeDefined();

    fireEvent.click(
      screen.getByRole("button", { name: "Wipe and start over" }),
    );
    await flush();

    expect(log.some((call) => call.cmd === "account_status")).toBe(true);
    expect(log.some((call) => call.cmd === "account_clear")).toBe(true);
    expect(
      screen.getByRole("dialog", { name: "Connect a .mbox file" }),
    ).toBeDefined();
  });

  it("cancelling Start over keeps the source and stays on the error step", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(
        log,
        withBasename({
          account_import_mbox: () => {
            throw new Error("source_exists");
          },
          account_status: () => mboxAccount("Archive"),
          account_clear: () => freshStatus,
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

    fireEvent.click(screen.getByRole("button", { name: "Start over" }));
    await flush();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    expect(log.some((call) => call.cmd === "account_clear")).toBe(false);
    expect(
      screen.getByText("Another source is already active."),
    ).toBeDefined();
  });

  it("skips the wipe and returns to choose when no source remains", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(
        log,
        withBasename({
          account_import_mbox: () => {
            throw new Error("source_exists");
          },
          account_status: () => freshStatus,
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

    expect(screen.getByText("Another source is already active.")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Start over" }));
    await flush();

    expect(log.some((call) => call.cmd === "account_clear")).toBe(false);
    expect(
      screen.getByRole("dialog", { name: "Connect a .mbox file" }),
    ).toBeDefined();
  });

  it("maps rollback_failed to its copy with the same Start over escape", async () => {
    mockCommands(
      loggingHandler(
        [],
        withBasename({
          account_import_mbox: () => {
            throw new Error("rollback_failed");
          },
          account_status: () => mboxAccount("Archive"),
          account_clear: () => freshStatus,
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

    expect(
      screen.getByText(
        "The import failed and its cleanup did not complete. Start over to wipe it.",
      ),
    ).toBeDefined();
    expect(
      screen.getByRole("button", { name: "Start over" }),
    ).toBeDefined();
  });
});

describe("unreadable archive", () => {
  it("opens on the archive error step while the status pull is failed", () => {
    mockCommands(() => null);
    $accountStatusFailed.set(true);
    render(<AddAccountDialog mode="first-run" />);

    expect(screen.getByText("Something went wrong.")).toBeDefined();
    expect(
      screen.getByText("The local archive could not be read."),
    ).toBeDefined();
    expect(screen.getByRole("button", { name: "Try again" })).toBeDefined();
  });

  it("Try again returns to the choose step when no source exists after the re-pull", async () => {
    mockCommands(
      loggingHandler([], {
        account_status: () => freshStatus,
      }),
    );
    $accountStatusFailed.set(true);
    render(<AddAccountDialog mode="first-run" />);
    await flush();

    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await flush();

    expect(
      screen.getByRole("dialog", { name: "Connect a .mbox file" }),
    ).toBeDefined();
    expect($accountStatusFailed.get()).toBe(false);
  });

  it("Try again stays on the archive error step when the re-pull exhausts its retries", async () => {
    mockCommands(
      loggingHandler([], {
        account_status: () => {
          throw new Error("store unavailable");
        },
      }),
    );
    $accountStatusFailed.set(true);
    render(<AddAccountDialog mode="first-run" />);
    await flush();

    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await flush(5300);

    expect(screen.getByText("Something went wrong.")).toBeDefined();
    expect(
      screen.getByText("The local archive could not be read."),
    ).toBeDefined();
  });
});
