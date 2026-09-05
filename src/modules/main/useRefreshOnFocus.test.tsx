import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import { TauriEvent, emit } from "@tauri-apps/api/event";
import { useRefreshOnFocus } from "./useRefreshOnFocus";
import { mockCommands } from "../../testing/mock-commands";

afterEach(() => {
  cleanup();
  clearMocks();
});

function settle(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function RefreshHarness({ refresh }: { refresh: () => void | Promise<void> }) {
  useRefreshOnFocus(refresh);
  return null;
}

describe("useRefreshOnFocus", () => {
  it("invokes refresh once on mount", async () => {
    mockCommands(() => null);
    let pulls = 0;
    render(<RefreshHarness refresh={() => { pulls += 1; }} />);

    await settle();

    expect(pulls).toBe(1);
  });

  it("invokes refresh again when the window regains focus", async () => {
    mockCommands(() => null);
    let pulls = 0;
    render(
      <RefreshHarness
        refresh={() => {
          pulls += 1;
          return Promise.resolve();
        }}
      />,
    );
    await settle();
    expect(pulls).toBe(1);

    await emit(TauriEvent.WINDOW_FOCUS);
    await settle();

    expect(pulls).toBe(2);
  });

  it("holds focus events during an in-flight pull and retries once it settles", async () => {
    mockCommands(() => null);
    let releasePull!: () => void;
    const firstPull = new Promise<void>((resolve) => {
      releasePull = resolve;
    });
    let pulls = 0;
    render(
      <RefreshHarness
        refresh={() => {
          pulls += 1;
          return pulls === 1 ? firstPull : Promise.resolve();
        }}
      />,
    );
    await settle();
    expect(pulls).toBe(1);

    await emit(TauriEvent.WINDOW_FOCUS);
    await emit(TauriEvent.WINDOW_FOCUS);
    await emit(TauriEvent.WINDOW_FOCUS);
    await settle();
    expect(pulls).toBe(1);

    releasePull();
    await settle();

    expect(pulls).toBe(2);
  });

  it("stops invoking after unmount", async () => {
    mockCommands(() => null);
    let pulls = 0;
    const { unmount } = render(
      <RefreshHarness
        refresh={() => {
          pulls += 1;
          return Promise.resolve();
        }}
      />,
    );
    await settle();
    expect(pulls).toBe(1);

    unmount();
    await emit(TauriEvent.WINDOW_FOCUS);
    await settle();

    expect(pulls).toBe(1);
  });

  it("drops a pending retry when unmounted mid-pull", async () => {
    mockCommands(() => null);
    let releasePull!: () => void;
    const firstPull = new Promise<void>((resolve) => {
      releasePull = resolve;
    });
    let pulls = 0;
    const { unmount } = render(
      <RefreshHarness
        refresh={() => {
          pulls += 1;
          return firstPull;
        }}
      />,
    );
    await settle();

    await emit(TauriEvent.WINDOW_FOCUS);
    unmount();
    releasePull();
    await settle();

    expect(pulls).toBe(1);
  });
});
