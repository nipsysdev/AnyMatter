import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import PopoverPanel from "./PopoverPanel";
import { $mlxStatus } from "../mlx/store";
import { readyStatus } from "../mlx/fixtures";
import { $detectStatus } from "../detect/store";
import { EXPECTED_LABEL, watchingDetect } from "../detect/fixtures";
import { $jobs } from "../jobs/store";
import { jobsStatus } from "../jobs/fixtures";
import { $ingestStatus } from "../ingest/store";
import { EXPECTED_COUNTS_LABEL, readingIngest } from "../ingest/fixtures";

beforeEach(() => {
  $mlxStatus.set(null);
  $detectStatus.set(null);
  $jobs.set(null);
});

afterEach(() => {
  cleanup();
  clearMocks();
});

describe("PopoverPanel composition", () => {
  it("renders header, detect row, and chat panel from the shared atoms", () => {
    $mlxStatus.set(readyStatus);
    $detectStatus.set(watchingDetect());
    render(<PopoverPanel />);

    expect(screen.getByText("AnyMatter")).toBeDefined();
    expect(screen.getByRole("button", { name: "Quit" })).toBeDefined();
    expect(screen.getByText(EXPECTED_LABEL)).toBeDefined();
    expect(screen.getByText("Ask me anything.")).toBeDefined();
    expect(screen.getByRole("textbox")).toBeDefined();
  });

  it("falls back to the ingest counts line when every job slot is idle", () => {
    $mlxStatus.set(readyStatus);
    $ingestStatus.set(readingIngest());
    $jobs.set(jobsStatus());
    const { container } = render(<PopoverPanel />);

    expect(screen.getByText(EXPECTED_COUNTS_LABEL)).toBeDefined();
    expect(container.querySelector(".jobs")).toBeNull();
  });
});
