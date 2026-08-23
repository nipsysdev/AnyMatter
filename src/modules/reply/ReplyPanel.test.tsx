import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import ReplyPanel from "./ReplyPanel";

// Story #37, toggles-only dismissal (2026-08-23): the panel is a pure
// component — no commands, no window API, no ESC handler. Close is the
// rail slot re-click (Rust-owned); this surface only takes focus and
// holds text.
afterEach(() => {
  cleanup();
});

describe("ReplyPanel", () => {
  it("renders the header, hint, and focused textarea", () => {
    render(<ReplyPanel />);
    const box = screen.getByLabelText("Quick reply");
    expect(box.tagName).toBe("TEXTAREA");
    // Focus handoff is the panel's whole point: mount must land focus
    // in the textarea (effects flush inside RTL's act).
    expect(document.activeElement).toBe(box);
    expect(screen.getByText("Quick reply")).toBeDefined();
    expect(screen.getByText(/rail icon/i)).toBeDefined();
  });

  it("renders no buttons — dismissal is the rail toggle's job", () => {
    render(<ReplyPanel />);
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("accepts typed text", () => {
    render(<ReplyPanel />);
    const box = screen.getByLabelText("Quick reply") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "hello there" } });
    expect(box.value).toBe("hello there");
  });

  it("ESC does nothing (toggles-only)", () => {
    render(<ReplyPanel />);
    fireEvent.keyDown(window, { key: "Escape" });
    // Still here — nothing listens.
    expect(screen.getByLabelText("Quick reply")).toBeDefined();
  });
});
