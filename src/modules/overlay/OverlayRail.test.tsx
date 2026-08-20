import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import OverlayRail from "./OverlayRail";

// Static spike rail (story #34): no stores, no IPC — the component is
// pure chrome, so these tests need no Tauri mocking at all.
afterEach(() => {
  cleanup();
});

describe("OverlayRail", () => {
  it("renders four placeholder slots", () => {
    render(<OverlayRail />);
    expect(screen.getAllByRole("img")).toHaveLength(4);
  });

  it("numbers the slots 1 through 4 in order", () => {
    render(<OverlayRail />);
    const slots = screen.getAllByRole("img");
    expect(slots.map((s) => s.getAttribute("data-slot"))).toEqual([
      "1",
      "2",
      "3",
      "4",
    ]);
  });

  it("marks exactly one accent slot, the first", () => {
    render(<OverlayRail />);
    const accented = screen
      .getAllByRole("img")
      .filter((s) => s.getAttribute("data-accent") === "true");
    expect(accented).toHaveLength(1);
    expect(accented[0].getAttribute("data-slot")).toBe("1");
  });

  it("renders no text content (placeholder shapes only)", () => {
    const { container } = render(<OverlayRail />);
    expect(container.textContent).toBe("");
  });

  it("exposes the rail as a named navigation landmark", () => {
    render(<OverlayRail />);
    expect(screen.getByRole("navigation", { name: "AnyMatter rail" })).toBeDefined();
  });

  it("keeps the same slot elements across rerenders (keyed stability)", () => {
    const { rerender } = render(<OverlayRail />);
    const first = screen.getAllByRole("img")[0];
    rerender(<OverlayRail />);
    expect(screen.getAllByRole("img")[0]).toBe(first);
  });
});
