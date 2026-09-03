import { useEffect, type RefObject } from "react";
import { atom } from "nanostores";

// Which toolbar popover is open — a single slot, so the status and
// settings menus can never be open at the same time.
export type OpenMenu = "status" | "settings" | null;

export const $openMenu = atom<OpenMenu>(null);

export function toggleMenu(menu: Exclude<OpenMenu, null>): void {
  $openMenu.set($openMenu.get() === menu ? null : menu);
}

export function closeMenu(): void {
  $openMenu.set(null);
}

// While a popover is open, Escape and any pointerdown outside its
// container close it.
export function useMenuDismiss(open: boolean, ref: RefObject<HTMLElement | null>): void {
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") closeMenu();
    };
    const onPointerDown = (e: PointerEvent) => {
      const root = ref.current;
      if (root && e.target instanceof Node && !root.contains(e.target)) {
        closeMenu();
      }
    };
    document.addEventListener("keydown", onKey);
    document.addEventListener("pointerdown", onPointerDown);
    return () => {
      document.removeEventListener("keydown", onKey);
      document.removeEventListener("pointerdown", onPointerDown);
    };
  }, [open, ref]);
}
