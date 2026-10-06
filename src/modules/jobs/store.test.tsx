import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, render, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import { mockCommands } from "../../testing/mock-commands";
import { EVENTS } from "../ipc";
import { jobsStatus } from "./fixtures";

afterEach(() => {
  cleanup();
  clearMocks();
});

// initJobs latches its init guard for the app lifetime; reset the module
// registry so each test gets a fresh guard and its own mocked event bus.
async function freshJobs() {
  vi.resetModules();
  return await import("./store");
}

function settle(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

describe("initJobs", () => {
  it("renders a fetching_model update arriving over the jobs event stream", async () => {
    const calls = mockCommands((cmd) =>
      cmd === "jobs_status" ? jobsStatus() : null,
    );
    const { initJobs } = await freshJobs();
    const { default: JobsRow } = await import("./JobsRow");

    await act(async () => {
      initJobs();
      await settle();
    });
    const { container } = render(<JobsRow />);
    expect(container.querySelector(".jobs")).toBeNull();

    await act(async () => {
      await emit(
        EVENTS.jobsStatus,
        jobsStatus({
          embedding_backfill: {
            phase: "fetching_model",
            processed: 2500,
            total: 10_000,
            updatedAtUnixMs: Date.now(),
          },
        }),
      );
    });

    expect(calls).toContain("jobs_status");
    expect(
      (container.querySelector(".jobs-label") as HTMLElement).textContent,
    ).toBe("Semantic index 25%");
    const dot = container.querySelector(".jobs .dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("loading");
  });

  it("renders the verbatim download failure from the event stream", async () => {
    mockCommands((cmd) => (cmd === "jobs_status" ? jobsStatus() : null));
    const { initJobs } = await freshJobs();
    const { default: JobsRow } = await import("./JobsRow");

    await act(async () => {
      initJobs();
      await settle();
    });
    const { container } = render(<JobsRow />);

    await act(async () => {
      await emit(
        EVENTS.jobsStatus,
        jobsStatus({
          embedding_backfill: {
            phase: "error",
            message:
              "the model file changed upstream — this app needs an update",
            updatedAtUnixMs: Date.now() - 60_000,
          },
        }),
      );
    });

    expect(
      (container.querySelector(".jobs-label") as HTMLElement).textContent,
    ).toBe("the model file changed upstream — this app needs an update");
    expect(screen.queryByText("Semantic index error")).toBeNull();
  });
});
