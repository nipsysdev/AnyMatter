import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import AddAccountDialog, {
  ACCESS_POLL_INTERVAL_MS,
  CONNECTED_SCREEN_MS,
} from "./AddAccountDialog";
import { $accountStatus } from "./store";
import { $jobs } from "../jobs/store";
import { $ingestStatus } from "../ingest/store";
import { $mlxStatus } from "../mlx/store";
import { readyStatus } from "../mlx/fixtures";
import { jobsStatus } from "../jobs/fixtures";
import { mockCommands } from "../../testing/mock-commands";
import type { AccountStatus, SourceKind } from "./ipc";

const appleStatus: AccountStatus = {
  source: { kind: "apple", label: "Apple Mail" },
  messageCount: 12400,
  access: "granted",
  mirrorPhase: "reading",
  extraction: null,
  embedding: null,
};

const freshStatus: AccountStatus = {
  source: null,
  messageCount: 0,
  access: "granted",
  mirrorPhase: "off",
  extraction: null,
  embedding: null,
};

function accountStatusFixture(source: SourceKind | null): AccountStatus {
  if (source === null) return freshStatus;
  return {
    ...appleStatus,
    source: {
      kind: source,
      label: source === "apple" ? "Apple Mail" : "Archive",
    },
  };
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

    expect(log.some((c) => c.cmd === "account_choose_apple_mail")).toBe(true);
    expect(screen.getByText("Reading Apple Mail")).toBeDefined();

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
    expect(screen.getByText(/You can change this later in System Settings/)).toBeDefined();

    await flush(ACCESS_POLL_INTERVAL_MS);
    const checksAfterOneTick = log.filter((c) => c.cmd === "account_check_access").length;
    expect(checksAfterOneTick).toBeGreaterThanOrEqual(2);
    expect(log.some((c) => c.cmd === "account_choose_apple_mail")).toBe(false);

    access = "granted";
    await flush(ACCESS_POLL_INTERVAL_MS);

    expect(log.some((c) => c.cmd === "account_choose_apple_mail")).toBe(true);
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

    expect(log.some((c) => c.cmd === "account_choose_apple_mail")).toBe(true);
    expect(log.some((c) => c.cmd === "open_full_disk_access_settings")).toBe(true);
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
      loggingHandler(log, {
        account_import_mbox: () =>
          new Promise<AccountStatus>((resolve) => {
            resolveImport = (status) => {
              void emit("account://progress", { phase: "importing", done: 400, total: 2000 });
              void emit("account://progress", {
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
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);

    expect(screen.getByRole("button", { name: "Drop your .mbox file here" })).toBeDefined();
    await act(async () => {
      void emit("tauri://drag-drop", {
        paths: ["/Users/x/Mail/Archive.mbox"],
        position: { x: 0, y: 0 },
      });
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(log.some((c) => c.cmd === "account_import_mbox")).toBe(true);
    expect(screen.getByText("Importing Archive.mbox")).toBeDefined();

    await act(async () => {
      void emit("account://progress", { phase: "importing", done: 400, total: 2000 });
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

  it("rejects a non-mbox drop with an inline message and never calls the backend", async () => {
    const log: InvokeLog[] = [];
    mockCommands(loggingHandler(log, {}));
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);

    await act(async () => {
      void emit("tauri://drag-drop", {
        paths: ["/Users/x/notes.txt"],
        position: { x: 0, y: 0 },
      });
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText(/That's not a \.mbox file/)).toBeDefined();
    expect(log.some((c) => c.cmd === "account_import_mbox")).toBe(false);
    expect(screen.getByRole("dialog")).toBeDefined();
  });
  it("rejects a multi-file drop", async () => {
    const log: InvokeLog[] = [];
    mockCommands(loggingHandler(log, {}));
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);

    await act(async () => {
      void emit("tauri://drag-drop", {
        paths: ["/a.mbox", "/b.mbox"],
        position: { x: 0, y: 0 },
      });
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("Choose one file at a time.")).toBeDefined();
    expect(log.some((c) => c.cmd === "account_import_mbox")).toBe(false);
  });

  it("maps import failures to their copy and recovers through Try again", async () => {
    const log: InvokeLog[] = [];
    mockCommands(
      loggingHandler(log, {
        account_import_mbox: () => {
          throw new Error("import_no_messages");
        },
      }),
    );
    render(<AddAccountDialog mode="first-run" />);
    await chooseSource(/\.mbox file/);

    await act(async () => {
      void emit("tauri://drag-drop", {
        paths: ["/Users/x/Empty.mbox"],
        position: { x: 0, y: 0 },
      });
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByText("That file contains no messages.")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await flush();
    expect(screen.getByRole("button", { name: "Drop your .mbox file here" })).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(screen.getByRole("dialog", { name: "Connect a mail source" })).toBeDefined();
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

    expect(log.some((c) => c.cmd === "account_clear")).toBe(true);
    expect(screen.getByText("AnyMatter would like to read your Mail")).toBeDefined();
  });

  it("closes silently when the current source is chosen again", async () => {
    const log: InvokeLog[] = [];
    mockCommands(loggingHandler(log, {}));
    $accountStatus.set(accountStatusFixture("apple"));
    render(<AddAccountDialog mode="switcher" />);

    await chooseSource(/Apple Mail/);

    expect(screen.queryByRole("dialog")).toBeNull();
    expect(log.some((c) => c.cmd === "account_clear")).toBe(false);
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
