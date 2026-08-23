import { afterEach, describe, expect, it } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import OverlayRail from "./OverlayRail";
import { mockCommands } from "../../testing/mock-commands";

// Stories #10/#37: slots are TOOL TOGGLES with icon glyphs; the reply
// slot's pressed state mirrors the PANEL (Rust-owned — driven by the
// reply://state event, not local clicks). Tests run under mockIPC
// (shared helper). Order matters: cleanup() unmounts while mocks are
// live, THEN clearMocks() tears them down — reversed, an in-flight
// unlisten crashes (see the tauri-vitest mocking skill).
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
  it("renders four tool buttons plus the grip", () => {
    setup();
    render(<OverlayRail />);
    expect(screen.getAllByRole("button")).toHaveLength(5);
    expect(screen.getAllByRole("button", { name: /Summarize|Actions|Quick reply|Search mail/ })).toHaveLength(4);
  });

  it("numbers the slots 1 through 4 in order", () => {
    setup();
    render(<OverlayRail />);
    expect(
      screen
        .getAllByRole("button")
        .filter((b) => b.classList.contains("rail-slot"))
        .map((b) => b.getAttribute("data-slot")),
    ).toEqual(["1", "2", "3", "4"]);
  });

  it("starts with every tool off", () => {
    setup();
    render(<OverlayRail />);
    const pressed = screen
      .getAllByRole("button")
      .filter((b) => b.getAttribute("aria-pressed") === "true");
    expect(pressed).toHaveLength(0);
  });

  it("toggles a non-panel slot on and off on repeated clicks", () => {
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

  it("toggles non-panel slots independently", () => {
    setup();
    render(<OverlayRail />);
    const [slot1, slot2] = screen.getAllByRole("button");
    fireEvent.click(slot2);
    expect(slot1.getAttribute("aria-pressed")).toBe("false");
    expect(slot2.getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(slot1);
    expect(slot1.getAttribute("aria-pressed")).toBe("true");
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

  it("does not locally toggle the reply slot — Rust owns its state", () => {
    const { clicked } = setup();
    render(<OverlayRail />);
    const slot3 = screen
      .getAllByRole("button")
      .find((b) => b.getAttribute("data-slot") === "3")!;
    fireEvent.click(slot3);
    fireEvent.click(slot3);
    expect(clicked).toEqual([3, 3]);
    expect(slot3.getAttribute("aria-pressed")).toBe("false");
  });

  it("springs the reply toggle from reply://state events", async () => {
    // mockCommands runs with shouldMockEvents: true — the mocks'
    // in-memory event bus registers listeners (synchronously inside
    // listen()) and emit() dispatches to them (e.payload intact).
    const { calls } = setup();
    render(<OverlayRail />);
    const slot3 = screen
      .getAllByRole("button")
      .find((b) => b.getAttribute("data-slot") === "3")!;
    await act(async () => {
      await emit("reply://state", { open: true, slot: 3 });
    });
    expect(slot3.getAttribute("aria-pressed")).toBe("true");
    await act(async () => {
      await emit("reply://state", { open: false, slot: 3 });
    });
    expect(slot3.getAttribute("aria-pressed")).toBe("false");
    // Event traffic never reaches the command recorder.
    expect(calls).toHaveLength(0);
  });

  it("renders an icon glyph per slot with tool names", () => {
    setup();
    render(<OverlayRail />);
    for (const name of ["Summarize", "Actions", "Quick reply", "Search mail"]) {
      expect(screen.getByRole("button", { name })).toBeDefined();
    }
    expect(screen.getAllByRole("button")[0].querySelector("svg")).not.toBeNull();
  });

  it("grip shows the grabbing look only while a drag is live", async () => {
    // Mousedown arms the drag (class + command); the webview never
    // sees the mouseup (non-key panel), so Rust's overlay://drag-end
    // is what clears it — the sticky-hover bug's fix (2026-08-23).
    const { calls } = setup();
    render(<OverlayRail />);
    const grip = screen.getByRole("button", { name: "Move AnyMatter" });
    expect(grip.className).not.toContain("dragging");
    fireEvent.mouseDown(grip);
    expect(grip.className).toContain("dragging");
    expect(calls).toContain("rail_grip_drag");
    await act(async () => {
      await emit("overlay://drag-end", undefined);
    });
    expect(grip.className).not.toContain("dragging");
  });

  it("mouse clicks blur the slot; keyboard activation keeps focus", () => {
    setup();
    render(<OverlayRail />);
    const slot2 = screen
      .getAllByRole("button")
      .find((b) => b.getAttribute("data-slot") === "2")!;
    slot2.focus();
    expect(document.activeElement).toBe(slot2);
    // Keyboard activation (detail 0 — what RTL fireEvent sends and
    // what WebKit does for Enter/Space): focus is kept for a11y.
    fireEvent.click(slot2);
    expect(document.activeElement).toBe(slot2);
    expect(slot2.getAttribute("aria-pressed")).toBe("true");
    // Real mouse click (detail > 0): blur immediately — the non-key
    // webview never receives blur events, so focus would stick.
    fireEvent.click(slot2, { detail: 1 });
    expect(document.activeElement).not.toBe(slot2);
    expect(slot2.getAttribute("aria-pressed")).toBe("false");
  });

  it("grip ignores non-primary mouse buttons", () => {
    const { calls } = setup();
    render(<OverlayRail />);
    const grip = screen.getByRole("button", { name: "Move AnyMatter" });
    fireEvent.mouseDown(grip, { button: 2 });
    expect(calls).not.toContain("rail_grip_drag");
    fireEvent.mouseDown(grip, { button: 0 });
    expect(calls).toContain("rail_grip_drag");
  });

  it("keyboard: Enter invokes the grip command, arrows nudge", () => {
    const { calls } = setup();
    render(<OverlayRail />);
    const grip = screen.getByRole("button", { name: "Move AnyMatter" });
    fireEvent.keyDown(grip, { key: "Enter" });
    expect(calls).toContain("rail_grip_drag");
    fireEvent.keyDown(grip, { key: "ArrowDown" });
    expect(calls).toContain("rail_grip_nudge");
    // Non-movement keys do nothing.
    calls.length = 0;
    fireEvent.keyDown(grip, { key: "Escape" });
    expect(calls).toHaveLength(0);
  });

  it("unmounting mid-drag does not crash the pending listeners", () => {
    setup();
    const { unmount } = render(<OverlayRail />);
    const grip = screen.getByRole("button", { name: "Move AnyMatter" });
    fireEvent.mouseDown(grip);
    expect(() => unmount()).not.toThrow();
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
});
