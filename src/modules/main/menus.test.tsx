import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useRef } from "react";
import { useStore } from "@nanostores/react";
import { $openMenu, toggleMenu, useMenuDismiss } from "./menus";

beforeEach(() => {
  $openMenu.set(null);
});

afterEach(() => {
  cleanup();
});

function Probe() {
  const open = useStore($openMenu);
  const ref = useRef<HTMLDivElement>(null);
  useMenuDismiss(open === "status", ref);
  return (
    <div ref={ref} data-testid="menu">
      <button>inside</button>
    </div>
  );
}

describe("useMenuDismiss", () => {
  it("Escape closes the open menu", () => {
    render(<Probe />);
    act(() => toggleMenu("status"));

    fireEvent.keyDown(document, { key: "Escape" });

    expect($openMenu.get()).toBeNull();
  });

  it("pointerdown outside the menu container closes it", () => {
    render(<Probe />);
    act(() => toggleMenu("status"));

    fireEvent.pointerDown(document.body);

    expect($openMenu.get()).toBeNull();
  });

  it("pointerdown inside the menu container keeps it open", () => {
    render(<Probe />);
    act(() => toggleMenu("status"));

    fireEvent.pointerDown(screen.getByTestId("menu"));

    expect($openMenu.get()).toBe("status");
  });
});

describe("toggleMenu", () => {
  it("toggling the same menu twice returns to null", () => {
    act(() => {
      toggleMenu("status");
      toggleMenu("status");
    });

    expect($openMenu.get()).toBeNull();
  });
});
