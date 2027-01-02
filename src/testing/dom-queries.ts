import { screen } from "@testing-library/react";

export function queryByClassName(className: string): HTMLElement | null {
  return (
    screen
      .queryAllByRole("generic")
      .find((element) => element.classList.contains(className)) ?? null
  );
}

export function queryAllByClassName(className: string): HTMLElement[] {
  return screen
    .queryAllByRole("generic")
    .filter((element) => element.classList.contains(className));
}
