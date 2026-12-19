import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import AddAccountDialog from "./AddAccountDialog";
import {
  ACCESS_POLL_INTERVAL_MS,
  CONNECTED_SCREEN_MS,
} from "./useAddAccountFlow";
import { $accountStatus } from "./store";
import { appleAccount, mboxAccount, noSourceAccount } from "./fixtures";
import { $jobs } from "../jobs/store";
import { $ingestStatus } from "../ingest/store";
import {
  errorIngest,
  needsPermissionIngest,
  offIngest,
  readingIngest,
  unavailableIngest,
} from "../ingest/fixtures";
import { $mlxStatus } from "../mlx/store";
import { readyStatus } from "../mlx/fixtures";
import { jobsStatus } from "../jobs/fixtures";
import { EVENTS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";
import type { AccountStatus, SourceKind } from "./ipc";

const appleStatus = appleAccount();
const freshStatus = noSourceAccount();

function accountStatusFixture(source: SourceKind | null): AccountStatus {
  if (source === null) return freshStatus;
  return source === "apple" ? appleStatus : mboxAccount("Archive");
}

type InvokeLog = { cmd: string; payload?: unknown };

function loggingHandler(
  log: InvokeLog[],
  answers: Partial<Record<string, (payload?: unknown) => unknown>>,
) {
  return (cmd: string, payload?: unknown) => {
    log.push({ cmd, payload });
    const answer = answers[cmd];
    return answer === undefined ? null : answer(payload);
  };
}

// The dialog reads the file label through the Tauri path API; answer
// it the way the real command would.
function withBasename(
  answers: Partial<Record<string, (payload?: unknown) => unknown>>,
): Partial<Record<string, (payload?: unknown) => unknown>> {
  return {
    ...answers,
    "plugin:path|basename": (payload?: unknown) => {
      const path = (payload as { path: string }).path;
      return path.slice(path.lastIndexOf("/") + 1);
    },
  };
}

// Fake timers power the poll and the connected-screen countdown, so all
// async settling goes through timer advancement — waitFor's real
// timers would hang under them.
async function flush(ms = 0) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

async function chooseSource(name: RegExp | string) {
  fireEvent.click(screen.getByRole("radio", { name }));
  fireEvent.click(screen.getByRole("button", { name: "Continue" }));
  await flush();
}

const DROP_ZONE_LABEL = "Drop your .mbox file or exported mailbox here";
const DRAG_INSIDE = { x: 60, y: 40 };
const DRAG_OUTSIDE = { x: 420, y: 320 };

// happy-dom lays nothing out, so the hit-test's bounding rect is pinned
// to a fixed box and drag points are emitted against it.
function stubDropZoneRect() {
  const zone = screen.getByRole("button", { name: DROP_ZONE_LABEL });
  zone.getBoundingClientRect = () => ({
    x: 0,
    y: 0,
    width: 320,
    height: 200,
    left: 0,
    top: 0,
    right: 320,
    bottom: 200,
    toJSON: () => ({}),
  });
}

function dropFile(paths: string[], position: { x: number; y: number }) {
  void emit("tauri://drag-drop", { paths, position });
}

beforeEach(() => {
  // Reset before the test installs its own mock, never after it: RTL's
  // global cleanup unmounts at the end of the NEXT hook cycle, and an
  // unmount whose unlisten lands on a cleared mock rejects unhandled
  // (the rejection is created inside the API's combined unlisten, out
  // of reach of any local catch).
  clearMocks();
  vi.useFakeTimers();
  $accountStatus.set(null);
  $jobs.set(null);
  $ingestStatus.set(null);
  $mlxStatus.set(null);
});

afterEach(() => {
  vi.runOnlyPendingTimers();
  vi.useRealTimers();
});

describe("first-run choose step", () => {
  it("offers the two sources with the permission cost on the Apple Mail option", () => {
    mockCommands(() => null);
    render(<AddAccountDialog mode="first-run" />);

    expect(screen.getByRole("dialog", { name: "Connect a mail source" })).toBeDefined();
    expect(screen.getByRole("radio", { name: /Apple Mail/ })).toBeDefined();
    expect(screen.getByText(/Needs Full Disk Access/)).toBeDefined();
    expect(screen.getByRole("radio", { name: /\.mbox file/ })).toBeDefined();
  });

  it("is blocking: no close button, and Escape is refused", () => {
    mockCommands(() => null);
    render(<AddAccountDialog mode="first-run" />);

    expect(screen.queryByRole("button", { name: "Close" })).toBeNull();
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    expect(screen.getByRole("dialog")).toBeDefined();
  });

  it("keeps Continue disabled until a source is picked", () => {
    mockCommands(() => null);
    render(<AddAccountDialog mode="first-run" />);

    expect(
      screen.getByRole<HTMLButtonElement>("button", { name: "Continue" })
        .disabled,
    ).toBe(true);
  });

  it("wins the width override at the sm variant, replacing the vendored sm:max-w-sm", () => {
    mockCommands(() => null);
    render(<AddAccountDialog mode="first-run" />);

    const dialog = screen.getByRole("dialog");
    expect(dialog.className).toContain("sm:max-w-md");
    expect(dialog.className).not.toContain("sm:max-w-sm");
  });
});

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
                void emit(EVENTS.accountProgress, {
                  phase: "import_done",
                  messages: 2000,
                  conversations: 1900,
                  bodiesReady: 1990,
                  bodiesUnavailable: 10,
                });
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

  it("maps import failures to their copy and recovers through Try again", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(
        log,
        withBasename({
          account_import_mbox: () => {
            throw new Error("import_no_messages");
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
    expect(screen.queryByText("Something went wrong.")).toBeNull();
    expect(screen.queryByRole("button", { name: "Start over" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await flush();
    expect(
      screen.getByRole("button", { name: "Drop your .mbox file or exported mailbox here" }),
    ).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(screen.getByRole("dialog", { name: "Connect a mail source" })).toBeDefined();
  });

  it("shows an unknown rejection as the generic title with its detail", async () => {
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
    await chooseSource(/\.mbox file/);

    stubDropZoneRect();
    await act(async () => {
      dropFile(["/Users/x/Archive.mbox"], DRAG_INSIDE);
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("Something went wrong.")).toBeDefined();
    expect(screen.getByText("disk full")).toBeDefined();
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
    await chooseSource(/\.mbox file/);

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

  it("ignores progress payloads that are not the importing phase", async () => {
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
      void emit(EVENTS.accountProgress, {
        phase: "import_done",
        messages: 2000,
      });
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("0 of 0 messages")).toBeDefined();
  });
});

describe("escape hatch", () => {
  it("offers Start over on source_exists in first-run and wipes back to the choose step", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(
        log,
        withBasename({
          account_import_mbox: () => {
            throw new Error("source_exists");
          },
          account_clear: () => freshStatus,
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

    expect(screen.getByText("Another source is already active.")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Start over" }));
    await flush();

    expect(log.some((call) => call.cmd === "account_clear")).toBe(true);
    expect(
      screen.getByRole("dialog", { name: "Connect a mail source" }),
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
          account_clear: () => freshStatus,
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
        // The backend answers the clear only after emitting the
        // jobs://status and ingest://status resets; the harness has no
        // initStatusStream subscribers, so the resets land by setting
        // the atoms those events would update.
        account_clear: () => {
          $jobs.set(jobsStatus());
          $ingestStatus.set(offIngest());
          return freshStatus;
        },
        account_check_access: () => ({ access: "granted" }),
        account_choose_apple_mail: () => appleStatus,
      }),
    );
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
      $jobs.set(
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
