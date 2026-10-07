import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { clearMocks } from "@tauri-apps/api/mocks";
import { COMMANDS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";
import IngestRow from "./IngestRow";
import {
  EXPECTED_COUNTS_LABEL,
  errorIngest,
  needsPermissionIngest,
  offIngest,
  readingIngest,
  unavailableIngest,
} from "./fixtures";
import { $ingestStatus } from "./store";

beforeEach(() => {
  $ingestStatus.set(null);
});

afterEach(() => {
  clearMocks();
});

describe("IngestRow", () => {
  it("renders nothing while the ingest atom is null (no start-button flash)", () => {
    render(<IngestRow />);

    expect(
      screen.queryByText(
        /Local mail reading off|Needs Full Disk Access|Mail data unavailable|Reading failed/,
      ),
    ).toBeNull();
    expect(screen.queryByRole("button")).toBeNull();
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("shows the Read Apple Mail button when phase is off and fires ingest_start on click", async () => {
    const calls = mockCommands(() => null);
    $ingestStatus.set(offIngest());
    render(<IngestRow />);
    const user = userEvent.setup();

    await user.click(
      await screen.findByRole("button", { name: "Read Apple Mail" }),
    );
    expect(calls).toContain(COMMANDS.ingestStart);
  });

  it("shows the Open Settings button when phase is needs_permission and fires open_full_disk_access_settings", async () => {
    const calls = mockCommands(() => null);
    $ingestStatus.set(needsPermissionIngest());
    render(<IngestRow />);
    const user = userEvent.setup();

    expect(
      screen.queryByRole("button", { name: "Read Apple Mail" }),
    ).toBeNull();
    await user.click(
      await screen.findByRole("button", { name: "Open Settings" }),
    );
    expect(calls).toContain(COMMANDS.openFullDiskAccessSettings);
  });

  it("labels the row with the message, mailbox, and conversation counts while reading", () => {
    $ingestStatus.set(readingIngest());
    render(<IngestRow />);

    expect(screen.getByText(EXPECTED_COUNTS_LABEL)).toBeDefined();
    const dot = screen.getByRole("status");
    expect(dot.getAttribute("data-state")).toBe("ready");
    expect(dot.getAttribute("aria-label")).toBe("Reading Apple Mail");
  });

  it("appends the backend detail after the label when mail data is unavailable", () => {
    $ingestStatus.set(unavailableIngest("no Mail database"));
    render(<IngestRow />);

    expect(
      screen.getByText("Mail data unavailable · no Mail database"),
    ).toBeDefined();
  });

  it("shows the detail with a Retry button when reading failed; Retry fires ingest_start", async () => {
    const calls = mockCommands(() => null);
    $ingestStatus.set(errorIngest("database busy"));
    render(<IngestRow />);
    const user = userEvent.setup();

    expect(screen.getByText("Reading failed · database busy")).toBeDefined();
    await user.click(await screen.findByRole("button", { name: "Retry" }));
    expect(calls).toContain(COMMANDS.ingestStart);
  });
});
