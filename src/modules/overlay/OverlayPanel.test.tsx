import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import OverlayPanel from "./OverlayPanel";
import { summarize } from "./store";
import { $detectStatus } from "../detect/store";
import type { Frame } from "../detect/store";
import {
  needsPermissionDetect,
  offDetect,
  watchingDetect,
} from "../detect/fixtures";

const roundFrame: Frame = { x: 128.4, y: 64.2, width: 1023.6, height: 767.9 };
const ROUNDED_FRAME_TEXT = "128,64 1024×768";

beforeEach(() => {
  $detectStatus.set(null);
});

afterEach(() => {
  cleanup();
  clearMocks();
});

describe("OverlayPanel", () => {
  it("renders the waiting summary while the detect atom is null", () => {
    const { container } = render(<OverlayPanel />);

    expect(screen.getByText("AnyMatter")).toBeDefined();
    expect(screen.getByText("waiting")).toBeDefined();
    expect(container.querySelector(".overlay-detail")).toBeNull();
    expect(container.querySelector(".overlay-frame")).toBeNull();
  });

  it("shows how to enable detection when phase is off", () => {
    $detectStatus.set(offDetect());
    const { container } = render(<OverlayPanel />);

    expect(screen.getByText("off")).toBeDefined();
    expect(screen.getByText("Enable detection in the popover")).toBeDefined();
    expect(container.querySelector(".overlay-frame")).toBeNull();
  });

  it("shows the permission hint when phase is needs_permission", () => {
    $detectStatus.set(needsPermissionDetect());
    const { container } = render(<OverlayPanel />);

    expect(screen.getByText("permission")).toBeDefined();
    expect(
      screen.getByText("Grant Accessibility in System Settings"),
    ).toBeDefined();
    const dot = container.querySelector(".overlay .overlay-dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("permission");
  });

  it("reports no mail client frontmost while watching undetected", () => {
    $detectStatus.set(
      watchingDetect({
        detected: false,
        appName: null,
        bundleId: null,
        kind: null,
        frame: null,
      }),
    );
    const { container } = render(<OverlayPanel />);

    expect(screen.getByText("watching")).toBeDefined();
    expect(screen.getByText("No mail client frontmost")).toBeDefined();
    expect(container.querySelector(".overlay-frame")).toBeNull();
  });

  it("shows the app name and rounded frame text when detected with a frame", () => {
    $detectStatus.set(watchingDetect({ frame: roundFrame }));
    const { container } = render(<OverlayPanel />);

    expect(screen.getByText("Mail")).toBeDefined();
    expect(screen.getByText("apple mail")).toBeDefined();
    expect(screen.getByText(ROUNDED_FRAME_TEXT)).toBeDefined();
    const dot = container.querySelector(".overlay .overlay-dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("watching");
  });

  it("omits the frame line when detected with no frame", () => {
    $detectStatus.set(watchingDetect({ frame: null }));
    const { container } = render(<OverlayPanel />);

    expect(screen.getByText("Mail")).toBeDefined();
    expect(screen.getByText("apple mail")).toBeDefined();
    expect(container.querySelector(".overlay-frame")).toBeNull();
  });
});

describe("summarize", () => {
  it("rounds frame coordinates and dimensions to integers", () => {
    expect(summarize(watchingDetect({ frame: roundFrame })).frameText).toBe(
      ROUNDED_FRAME_TEXT,
    );
  });

  it("spreads underscores in kind into spaces", () => {
    expect(summarize(watchingDetect({ kind: "gmail_browser" })).detail).toBe(
      "gmail browser",
    );
  });

  it("falls back to a generic badge when the app name is missing", () => {
    expect(summarize(watchingDetect({ appName: null })).badge).toBe(
      "mail client",
    );
  });

  it("returns the waiting summary for null status", () => {
    expect(summarize(null)).toEqual({
      badge: "waiting",
      detail: null,
      frameText: null,
    });
  });
});
