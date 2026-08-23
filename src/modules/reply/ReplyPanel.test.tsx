import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

// Module mock (not mockIPC — the panel calls the window API directly,
// no commands involved). vi.hoisted keeps the spy alive across the
// hoisted vi.mock factory.
const { hide } = vi.hoisted(() => ({ hide: vi.fn() }));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({ hide }),
}));

import ReplyPanel from "./ReplyPanel";

afterEach(() => {
  cleanup();
  hide.mockClear();
});

describe("ReplyPanel (story #37 spike)", () => {
  it("renders the quick-reply textarea and grabs focus on mount", () => {
    render(<ReplyPanel />);
    const box = screen.getByLabelText("Quick reply");
    expect(box.tagName).toBe("TEXTAREA");
    // Focus handoff is the panel's whole point: mount must land focus
    // in the textarea (effects flush inside RTL's act).
    expect(document.activeElement).toBe(box);
  });

  it("ESC hides the window", () => {
    render(<ReplyPanel />);
    fireEvent.keyDown(window, { key: "Escape" });
    expect(hide).toHaveBeenCalledTimes(1);
  });

  it("non-ESC keys do not hide", () => {
    render(<ReplyPanel />);
    fireEvent.keyDown(window, { key: "a" });
    fireEvent.keyDown(window, { key: "Enter" });
    expect(hide).not.toHaveBeenCalled();
  });
});
