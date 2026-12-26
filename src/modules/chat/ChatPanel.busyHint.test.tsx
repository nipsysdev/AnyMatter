import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { render, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import ChatPanel from "./ChatPanel";
import { $importing } from "../account/store";
import { $mlxStatus } from "../mlx/store";
import { jobsStatus } from "../jobs/fixtures";
import { $jobs } from "../jobs/store";
import { storeStatus } from "../store/fixtures";
import { $storeStatus } from "../store/store";
import { readyStatus, startingStatus } from "../mlx/fixtures";

beforeEach(() => {
  $mlxStatus.set(null);
  $importing.set(false);
  $storeStatus.set(null);
  $jobs.set(null);
});

afterEach(() => {
  clearMocks();
});

describe("chat busy hint", () => {
  const HINT = "Still reading your mail — answers might miss things";

  function hint(): HTMLElement | null {
    return (
      screen.queryAllByRole("generic").find((el) =>
        el.classList.contains("busy-hint"),
      ) ?? null
    );
  }

  it("shows the hint while an import is in flight", () => {
    $mlxStatus.set(readyStatus);
    $importing.set(true);
    render(<ChatPanel />);

    expect(screen.getByText(HINT)).toBeDefined();
  });

  it("shows the hint while a backfill job is running", () => {
    $mlxStatus.set(readyStatus);
    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed: 300,
          total: 31_000,
          updatedAtUnixMs: 1,
        },
      }),
    );
    render(<ChatPanel />);

    expect(screen.getByText(HINT)).toBeDefined();
  });

  it("shows the hint while the model is starting", () => {
    $mlxStatus.set(startingStatus);
    render(<ChatPanel />);

    expect(screen.getByText(HINT)).toBeDefined();
  });

  it("keeps the hint absent at rest", () => {
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);

    expect(hint()).toBeNull();
  });

  it("keeps the hint absent when only an error is recorded", () => {
    $mlxStatus.set(readyStatus);
    $storeStatus.set(storeStatus({ lastError: "sync blew up" }));
    render(<ChatPanel />);

    expect(hint()).toBeNull();
  });

  // Asserted at stylesheet level: the media query only applies in the shipped CSS.
  it("ships the reduced-motion override that stills the breathing", () => {
    const css = readFileSync(
      join(process.cwd(), "src", "modules", "chat", "ChatPanel.css"),
      "utf8",
    );
    const reduced = /@media \(prefers-reduced-motion: reduce\) \{[\s\S]*?\n\}/.exec(
      css,
    );
    expect(reduced).not.toBeNull();
    expect(reduced?.[0]).toContain(".busy-hint");
    expect(reduced?.[0]).toContain("animation: none");
  });

  // Asserted at stylesheet level: the hint must be centered and spaced
  // with the app's 8px related-group value, not a section gap.
  it("centers the hint and spaces it 8px above the input row", () => {
    const css = readFileSync(
      join(process.cwd(), "src", "modules", "chat", "ChatPanel.css"),
      "utf8",
    );
    const rule = /\.busy-hint \{[^}]*\}/.exec(css);
    expect(rule).not.toBeNull();
    const block = rule?.[0] ?? "";
    expect(block).toContain("text-align: center");
    expect(block).toContain("margin-bottom: 8px");
    expect(block).not.toContain("align-self: flex-end");
  });
});
