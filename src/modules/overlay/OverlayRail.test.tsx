import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import OverlayRail from "./OverlayRail";
import { mockCommands } from "../../testing/mock-commands";

// Story #10: slots are real buttons that toggle state and report
// clicks over IPC. The component invokes a Tauri command, so tests run
// under mockIPC (shared helper). Order matters: cleanup() unmounts
// while mocks are live, THEN clearMocks() tears them down — reversed,
// an in-flight unlisten crashes (see the tauri-vitest mocking skill).
afterEach(() => {
  cleanup();
  clearMocks();
});

function setup() {
  const clicked: number[] = [];
  const calls = mockCommands((cmd, payload) => {
    if (cmd === "rail_icon_clicked") {
      clicked.push((payload as { slot: number }).slot);
    }
  });
  return { clicked, calls };
}

describe("OverlayRail", () => {
  it("renders four buttons", () => {
    setup();
    render(<OverlayRail />);
    expect(screen.getAllByRole("button")).toHaveLength(4);
  });

  it("numbers the slots 1 through 4 in order", () => {
    setup();
    render(<OverlayRail />);
    expect(screen.getAllByRole("button").map((b) => b.getAttribute("data-slot"))).toEqual([
      "1",
      "2",
      "3",
      "4",
    ]);
  });

  it("marks exactly one pressed slot initially, the first", () => {
    setup();
    render(<OverlayRail />);
    const pressed = screen
      .getAllByRole("button")
      .filter((b) => b.getAttribute("aria-pressed") === "true");
    expect(pressed).toHaveLength(1);
    expect(pressed[0].getAttribute("data-slot")).toBe("1");
  });

  it("toggles a slot on and off on repeated clicks", () => {
    setup();
    render(<OverlayRail />);
    const slot2 = screen
      .getAllByRole("button")
      .find((b) => b.getAttribute("data-slot") === "2")!;
    expect(slot2.getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(slot2);
    expect(slot2.getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(slot2);
    expect(slot2.getAttribute("aria-pressed")).toBe("false");
  });

  it("toggles slots independently", () => {
    setup();
    render(<OverlayRail />);
    const [slot1, slot2] = screen.getAllByRole("button");
    fireEvent.click(slot2);
    expect(slot1.getAttribute("aria-pressed")).toBe("true");
    expect(slot2.getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(slot1);
    expect(slot1.getAttribute("aria-pressed")).toBe("false");
    expect(slot2.getAttribute("aria-pressed")).toBe("true");
  });

  it("reports each click to the rail_icon_clicked command with the slot number", () => {
    const { clicked, calls } = setup();
    render(<OverlayRail />);
    const buttons = screen.getAllByRole("button");
    fireEvent.click(buttons[1]);
    fireEvent.click(buttons[1]);
    fireEvent.click(buttons[3]);
    // The mocked invoke runs its body synchronously on call, so the
    // recording is complete right after the clicks resolve.
    expect(calls.filter((c) => c === "rail_icon_clicked")).toHaveLength(3);
    expect(clicked).toEqual([2, 2, 4]);
  });

  it("renders no text content (icon shapes only)", () => {
    setup();
    const { container } = render(<OverlayRail />);
    expect(container.textContent).toBe("");
  });

  it("exposes the rail as a named navigation landmark", () => {
    setup();
    render(<OverlayRail />);
    expect(screen.getByRole("navigation", { name: "AnyMatter rail" })).toBeDefined();
  });

  it("keeps the same slot elements across rerenders (keyed stability)", () => {
    setup();
    const { rerender } = render(<OverlayRail />);
    const first = screen.getAllByRole("button")[0];
    rerender(<OverlayRail />);
    expect(screen.getAllByRole("button")[0]).toBe(first);
  });
});
