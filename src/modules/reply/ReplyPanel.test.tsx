import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import ReplyPanel from "./ReplyPanel";
import { mockCommands } from "../../testing/mock-commands";

// Story #37: all dismiss paths funnel through the close_reply_panel
// command (never a direct JS window hide) so Rust clears the wanted
// flag and the rail toggle springs back. Order matters: cleanup()
// before clearMocks() (see the tauri-vitest mocking skill).
afterEach(() => {
  cleanup();
  clearMocks();
});

function setup() {
  const commands: string[] = [];
  const calls = mockCommands((cmd) => {
    commands.push(cmd);
  });
  return { commands, calls };
}

describe("ReplyPanel", () => {
  it("renders the header, close button, and focused textarea", () => {
    setup();
    render(<ReplyPanel />);
    const box = screen.getByLabelText("Quick reply");
    expect(box.tagName).toBe("TEXTAREA");
    // Focus handoff is the panel's whole point: mount must land focus
    // in the textarea (effects flush inside RTL's act).
    expect(document.activeElement).toBe(box);
    expect(screen.getByRole("button", { name: "Close panel" })).toBeDefined();
  });

  it("ESC invokes close_reply_panel", () => {
    const { commands } = setup();
    render(<ReplyPanel />);
    fireEvent.keyDown(window, { key: "Escape" });
    expect(commands).toContain("close_reply_panel");
  });

  it("the close button invokes close_reply_panel", () => {
    const { commands } = setup();
    render(<ReplyPanel />);
    fireEvent.click(screen.getByRole("button", { name: "Close panel" }));
    expect(commands).toContain("close_reply_panel");
  });

  it("non-ESC keys do not close", () => {
    const { commands } = setup();
    render(<ReplyPanel />);
    fireEvent.keyDown(window, { key: "a" });
    fireEvent.keyDown(window, { key: "Enter" });
    expect(commands).not.toContain("close_reply_panel");
  });
});
