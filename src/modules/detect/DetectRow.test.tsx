import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { clearMocks } from "@tauri-apps/api/mocks";
import { COMMANDS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";
import DetectRow from "./DetectRow";
import {
  EXPECTED_LABEL,
  needsPermissionDetect,
  offDetect,
  watchingDetect,
} from "./fixtures";
import { $detectStatus } from "./store";

beforeEach(() => {
  $detectStatus.set(null);
});

afterEach(() => {
  cleanup();
  clearMocks();
});

describe("DetectRow", () => {
  it("renders nothing while the detect atom is null (no start-button flash)", () => {
    const { container } = render(<DetectRow />);

    expect(container.querySelector(".detect")).toBeNull();
    expect(screen.queryByRole("button", { name: "Detect mail app" })).toBeNull();
  });

  it("shows the Detect mail app button when phase is off and fires detect_start on click", async () => {
    const calls = mockCommands(() => null);
    $detectStatus.set(offDetect());
    render(<DetectRow />);
    const user = userEvent.setup();

    await user.click(await screen.findByRole("button", { name: "Detect mail app" }));
    expect(calls).toContain(COMMANDS.detectStart);
  });

  it("shows the Open Settings button when phase is needs_permission and fires open_accessibility_settings", async () => {
    const calls = mockCommands(() => null);
    $detectStatus.set(needsPermissionDetect());
    render(<DetectRow />);
    const user = userEvent.setup();

    expect(screen.queryByRole("button", { name: "Detect mail app" })).toBeNull();
    await user.click(await screen.findByRole("button", { name: "Open Settings" }));
    expect(calls).toContain(COMMANDS.openAccessibilitySettings);
  });

  it("labels the row with the rounded window frame when watching and detected", () => {
    $detectStatus.set(watchingDetect());
    const { container } = render(<DetectRow />);

    expect(screen.getByText(EXPECTED_LABEL)).toBeDefined();
    const dot = container.querySelector(".detect .dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("ready");
    expect(dot.getAttribute("aria-label")).toBe("Mail client detected");
  });

  it("labels the row 'No email client frontmost' when watching but not detected", () => {
    $detectStatus.set(watchingDetect({ detected: false, frame: null }));
    const { container } = render(<DetectRow />);

    expect(screen.getByText("No email client frontmost")).toBeDefined();
    const dot = container.querySelector(".detect .dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("loading");
    expect(dot.getAttribute("aria-label")).toBe("No mail client");
  });
});
