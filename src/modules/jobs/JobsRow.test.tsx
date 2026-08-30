import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, render, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import JobsRow, { DWELL_MS, selectVisibleJob } from "./JobsRow";
import { jobsStatus } from "./fixtures";
import { $jobs } from "./store";

const fr = new Intl.NumberFormat("fr");

beforeEach(() => {
  $jobs.set(null);
});

afterEach(() => {
  cleanup();
  clearMocks();
  vi.useRealTimers();
});

describe("JobsRow", () => {
  it("renders nothing before the first status arrives", () => {
    const { container } = render(<JobsRow />);

    expect(container.querySelector(".jobs")).toBeNull();
  });

  it("renders nothing when every job slot is idle", () => {
    $jobs.set(jobsStatus());
    const { container } = render(<JobsRow />);

    expect(container.querySelector(".jobs")).toBeNull();
  });

  it("shows the formatted counts line for a running job", () => {
    $jobs.set(
      jobsStatus({
        body_backfill: {
          phase: "running",
          processed: 1789,
          total: 11806,
          updatedAtUnixMs: Date.now(),
        },
      }),
    );
    const { container } = render(<JobsRow />);

    const label = container.querySelector(".jobs-label") as HTMLElement;
    expect(label.textContent).toBe(
      `${fr.format(1789)} / ${fr.format(11806)} Message bodies`,
    );
    const dot = container.querySelector(".jobs .dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("loading");
    expect(dot.getAttribute("aria-label")).toBe(
      `${fr.format(1789)} / ${fr.format(11806)} Message bodies`,
    );
  });

  it("prefers the most recently updated running job", () => {
    const now = Date.now();
    $jobs.set(
      jobsStatus({
        mirror_sync: {
          phase: "running",
          processed: 10,
          total: 500,
          updatedAtUnixMs: now - 5000,
        },
        body_backfill: {
          phase: "running",
          processed: 1789,
          total: 11806,
          updatedAtUnixMs: now,
        },
      }),
    );
    render(<JobsRow />);

    const label = document.querySelector(".jobs-label") as HTMLElement;
    expect(label.textContent).toBe(
      `${fr.format(1789)} / ${fr.format(11806)} Message bodies`,
    );
    expect(screen.queryByText(/Mail mirror/)).toBeNull();
  });

  it("prefers the mirror job when it is the most recently updated runner", () => {
    const now = Date.now();
    $jobs.set(
      jobsStatus({
        mirror_sync: {
          phase: "running",
          processed: 10,
          total: 500,
          updatedAtUnixMs: now,
        },
        body_backfill: {
          phase: "running",
          processed: 1789,
          total: 11806,
          updatedAtUnixMs: now - 5000,
        },
      }),
    );
    render(<JobsRow />);

    const label = document.querySelector(".jobs-label") as HTMLElement;
    expect(label.textContent).toBe(
      `${fr.format(10)} / ${fr.format(500)} Mail mirror`,
    );
    expect(screen.queryByText(/Message bodies/)).toBeNull();
  });

  it("shows a done line within the dwell and hides once it expires", () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "done",
          processed: 42,
          total: 42,
          updatedAtUnixMs: Date.now(),
        },
      }),
    );
    render(<JobsRow />);

    expect(screen.getByText("Extraction done")).toBeDefined();

    act(() => {
      vi.advanceTimersByTime(DWELL_MS + 1);
    });
    expect(screen.queryByText("Extraction done")).toBeNull();
  });

  it("re-arms the dwell timer so a second staggered done job also hides", () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    const now = Date.now();
    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "done",
          processed: 42,
          total: 42,
          updatedAtUnixMs: now - 2000,
        },
        mirror_sync: {
          phase: "done",
          processed: 7,
          total: 7,
          updatedAtUnixMs: now,
        },
      }),
    );
    render(<JobsRow />);

    expect(screen.getByText("Mail mirror done")).toBeDefined();

    act(() => {
      vi.advanceTimersByTime(DWELL_MS - 2000 + 1);
    });
    expect(screen.getByText("Mail mirror done")).toBeDefined();

    act(() => {
      vi.advanceTimersByTime(2000);
    });
    expect(screen.queryByText("Mail mirror done")).toBeNull();
  });

  it("hides the completion after a running job transitions to done in place", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    $jobs.set(
      jobsStatus({
        mirror_sync: {
          phase: "running",
          processed: 7,
          total: 7,
          updatedAtUnixMs: Date.now(),
        },
      }),
    );
    render(<JobsRow />);

    expect(
      screen.getByText(`${fr.format(7)} / ${fr.format(7)} Mail mirror`),
    ).toBeDefined();

    await act(async () => {
      $jobs.set(
        jobsStatus({
          mirror_sync: {
            phase: "done",
            processed: 7,
            total: 7,
            updatedAtUnixMs: Date.now(),
          },
        }),
      );
    });
    expect(screen.getByText("Mail mirror done")).toBeDefined();

    act(() => {
      vi.advanceTimersByTime(DWELL_MS + 1);
    });
    expect(screen.queryByText("Mail mirror done")).toBeNull();
  });

  it("never shows a done line that is already stale on first render", () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    $jobs.set(
      jobsStatus({
        mirror_sync: {
          phase: "done",
          processed: 7,
          total: 7,
          updatedAtUnixMs: Date.now() - (DWELL_MS + 1000),
        },
      }),
    );
    const { container } = render(<JobsRow />);

    expect(container.querySelector(".jobs")).toBeNull();

    act(() => {
      vi.advanceTimersByTime(DWELL_MS * 2);
    });
    expect(container.querySelector(".jobs")).toBeNull();
  });

  it("keeps an error visible far past the dwell window", () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    $jobs.set(
      jobsStatus({
        body_backfill: {
          phase: "error",
          processed: 3,
          total: 9,
          updatedAtUnixMs: Date.now() - 60_000,
        },
      }),
    );
    const { container } = render(<JobsRow />);

    expect(screen.getByText("Message bodies error")).toBeDefined();
    const dot = container.querySelector(".jobs .dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("failed");

    act(() => {
      vi.advanceTimersByTime(600_000);
    });
    expect(screen.getByText("Message bodies error")).toBeDefined();
  });

  it("lets an error win over a newer running job", () => {
    const now = Date.now();
    $jobs.set(
      jobsStatus({
        mirror_sync: {
          phase: "running",
          processed: 1,
          total: 2,
          updatedAtUnixMs: now,
        },
        body_backfill: {
          phase: "error",
          processed: 3,
          total: 9,
          updatedAtUnixMs: now - 10_000,
        },
      }),
    );
    render(<JobsRow />);

    expect(screen.getByText("Message bodies error")).toBeDefined();
    expect(screen.queryByText(/Mail mirror/)).toBeNull();
  });
});

describe("selectVisibleJob", () => {
  it("keeps a done job visible exactly at the dwell boundary and hides it one ms later", () => {
    const updatedAtUnixMs = 1_000_000;
    const status = jobsStatus({
      extraction_backfill: {
        phase: "done",
        processed: 3,
        total: 3,
        updatedAtUnixMs,
      },
    });

    expect(selectVisibleJob(status, updatedAtUnixMs + DWELL_MS)?.id).toBe(
      "extraction_backfill",
    );
    expect(selectVisibleJob(status, updatedAtUnixMs + DWELL_MS + 1)).toBeNull();
  });

  it("prefers an error over a fresh done job", () => {
    const now = 5_000_000;
    const status = jobsStatus({
      mirror_sync: {
        phase: "error",
        processed: 1,
        total: 9,
        updatedAtUnixMs: now - 60_000,
      },
      body_backfill: {
        phase: "done",
        processed: 5,
        total: 5,
        updatedAtUnixMs: now,
      },
    });

    expect(selectVisibleJob(status, now)?.id).toBe("mirror_sync");
  });

  it("breaks an error tie by the most recent update", () => {
    const now = 5_000_000;
    const status = jobsStatus({
      mirror_sync: {
        phase: "error",
        processed: 1,
        total: 9,
        updatedAtUnixMs: now - 30_000,
      },
      body_backfill: {
        phase: "error",
        processed: 2,
        total: 9,
        updatedAtUnixMs: now - 5_000,
      },
    });

    expect(selectVisibleJob(status, now)?.id).toBe("body_backfill");
  });
});
