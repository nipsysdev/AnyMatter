import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { act, render, screen } from "@testing-library/react";
import SourceHandle from "./SourceHandle";
import { failedStatus } from "../mlx/fixtures";
import { $mlxStatus } from "../mlx/store";
import { $importing } from "../account/store";
import { $jobs } from "../jobs/store";
import {
  owner,
  readyJobs,
  resetSourceHandleAtoms,
  setHealthy,
  setRunningJob,
  T0,
  useFakeClock,
} from "./source-handle-test-helpers";

beforeEach(() => {
  resetSourceHandleAtoms();
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("ambient rotating label", () => {
  function ambient(): HTMLElement | null {
    return screen.queryByText(/^(Reading|Indexing|Preparing)…$/) ?? null;
  }

  it("cycles Reading, Indexing, Preparing on a three-second cadence with a soft fade", () => {
    useFakeClock();
    setHealthy();
    setRunningJob(1_000, T0);
    render(<SourceHandle />);

    expect(screen.getByText("Reading…")).toBeDefined();

    // The rotation interval fires: the current word fades out first —
    // the old word is still on screen through the fade window.
    act(() => {
      vi.advanceTimersByTime(3_000);
    });
    const fading = ambient();
    expect(fading).not.toBeNull();
    expect(fading?.classList.contains("source-handle-ambient-fading")).toBe(
      true,
    );
    expect(screen.getByText("Reading…")).toBeDefined();

    // The fade completes and the next word is in, holding its opacity.
    act(() => {
      vi.advanceTimersByTime(200);
    });
    expect(screen.getByText("Indexing…")).toBeDefined();
    expect(ambient()?.classList.contains("source-handle-ambient-fading")).toBe(
      false,
    );

    act(() => {
      vi.advanceTimersByTime(3_200);
    });
    expect(screen.getByText("Preparing…")).toBeDefined();

    // And the cycle wraps back to the first word.
    act(() => {
      vi.advanceTimersByTime(3_200);
    });
    expect(screen.getByText("Reading…")).toBeDefined();
  });

  it("keeps the label absent at rest — the header shows the address alone", () => {
    setHealthy();
    $jobs.set(readyJobs);
    render(<SourceHandle />);

    expect(ambient()).toBeNull();
    expect(screen.getByRole("button").textContent).toBe(owner);
  });

  it("keeps the label absent when only an error is recorded — the red dot wins", () => {
    setHealthy();
    $mlxStatus.set(failedStatus);
    render(<SourceHandle />);

    expect(ambient()).toBeNull();
    expect(screen.getByRole("button").textContent).toBe(owner);
  });

  it("sits to the left of the indicator on the same line", () => {
    setHealthy();
    act(() => {
      $importing.set(true);
    });
    const { container } = render(<SourceHandle />);

    const button = screen.getByRole("button");
    const label = ambient();
    expect(label).not.toBeNull();
    // eslint-disable-next-line testing-library/no-container, testing-library/no-node-access
    const indicator = container.querySelector(".source-handle-spinner");
    expect(indicator).not.toBeNull();
    // eslint-disable-next-line testing-library/no-node-access
    expect(button.firstElementChild).toBe(label);
    // eslint-disable-next-line testing-library/no-node-access
    expect(label?.nextElementSibling).toBe(indicator);
  });

  // Asserted at stylesheet level: the media query only applies in the shipped CSS.
  it("ships the reduced-motion override that disables the fade", () => {
    const css = readFileSync(
      join(process.cwd(), "src", "modules", "main", "SourceHandle.css"),
      "utf8",
    );
    const reduced = /@media \(prefers-reduced-motion: reduce\) \{[\s\S]*?\n\}/.exec(
      css,
    );
    expect(reduced).not.toBeNull();
    expect(reduced?.[0]).toContain(".source-handle-ambient");
    expect(reduced?.[0]).toContain("transition: none");
  });

  it("holds the first word without rotation under reduced motion", () => {
    vi.stubGlobal(
      "matchMedia",
      vi.fn().mockReturnValue({ matches: true }),
    );
    useFakeClock();
    setHealthy();
    setRunningJob(1_000, T0);
    render(<SourceHandle />);

    expect(screen.getByText("Reading…")).toBeDefined();
    // Far past several rotation periods: no advance, no fade out.
    act(() => {
      vi.advanceTimersByTime(10_000);
    });
    expect(screen.getByText("Reading…")).toBeDefined();
    expect(screen.queryByText("Indexing…")).toBeNull();
    expect(screen.queryByText("Preparing…")).toBeNull();
    expect(ambient()?.classList.contains("source-handle-ambient-fading")).toBe(
      false,
    );
  });
});
