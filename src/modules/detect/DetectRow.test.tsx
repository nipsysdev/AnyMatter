import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { COMMANDS } from "../ipc";
import DetectRow from "./DetectRow";
import { $detectStatus, type DetectStatus } from "./store";

function offDetect(): DetectStatus {
  return {
    phase: "off",
    detected: false,
    appName: null,
    bundleId: null,
    kind: null,
    frame: null,
  };
}

function needsPermissionDetect(): DetectStatus {
  return {
    phase: "needs_permission",
    detected: false,
    appName: null,
    bundleId: null,
    kind: null,
    frame: null,
  };
}

function watchingDetect(detected: boolean): DetectStatus {
  return {
    phase: "watching",
    detected,
    appName: "Mail",
    bundleId: "com.apple.mail",
    kind: "apple_mail",
    frame: detected
      ? { x: 395.4, y: 105.6, width: 1280.2, height: 720.9 }
      : null,
  };
}

// mockIPC wrapper that records every non-event command that reaches the mock.
function mockCommands(
  handler: (cmd: string, payload?: unknown) => unknown,
): string[] {
  const calls: string[] = [];
  mockIPC(
    (cmd, payload) => {
      calls.push(cmd);
      return handler(cmd, payload);
    },
    { shouldMockEvents: true },
  );
  return calls;
}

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
    $detectStatus.set(watchingDetect(true));
    const { container } = render(<DetectRow />);

    expect(screen.getByText("Mail · 395,106 1280×721")).toBeDefined();
    const dot = container.querySelector(".detect .dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("ready");
    expect(dot.getAttribute("aria-label")).toBe("Mail client detected");
  });

  it("labels the row 'No email client frontmost' when watching but not detected", () => {
    $detectStatus.set(watchingDetect(false));
    const { container } = render(<DetectRow />);

    expect(screen.getByText("No email client frontmost")).toBeDefined();
    const dot = container.querySelector(".detect .dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("loading");
    expect(dot.getAttribute("aria-label")).toBe("No mail client");
  });
});
