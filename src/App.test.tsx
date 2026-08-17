import { afterEach, describe, expect, it } from "vitest";
import {
  act,
  cleanup,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import App from "./App";

type ChatEvent = { event: "delta" | "done"; data: { text: string } };

type ChatInvokePayload = {
  prompt: string;
  onEvent: { onmessage?: (msg: ChatEvent) => void };
};

const readyStatus = {
  ready: true,
  base_url: "http://127.0.0.1:8787",
  phase: "ready",
  detail: "",
};

const startingStatus = {
  ready: false,
  base_url: null as string | null,
  phase: "starting",
  detail: "Loading model…",
};

function offDetect() {
  return {
    phase: "off" as const,
    detected: false,
    appName: null,
    bundleId: null,
    kind: null,
    frame: null,
  };
}

function needsPermissionDetect() {
  return {
    phase: "needs_permission" as const,
    detected: false,
    appName: null,
    bundleId: null,
    kind: null,
    frame: null,
  };
}

function watchingDetect(detected: boolean) {
  return {
    phase: "watching" as const,
    detected,
    appName: "Mail",
    bundleId: "com.apple.mail",
    kind: "apple_mail" as const,
    frame: detected
      ? { x: 395.4, y: 105.6, width: 1280.2, height: 720.9 }
      : null,
  };
}

// mockIPC wrapper that records every non-event command that reaches the mock.
// shouldMockEvents is always on so `listen`/`emit`/unlisten work and the
// App's event subscriptions unregister cleanly on cleanup.
function mockCommands(
  handler: (cmd: string, payload?: unknown) => unknown,
): string[] {
  const calls: string[] = [];
  mockIPC(
    (cmd, payload) => {
      calls.push(cmd);
      return handler(cmd, payload);
    },
    { shouldMockEvents: true },
  );
  return calls;
}

afterEach(() => {
  cleanup();
  clearMocks();
});

describe("App status flow", () => {
  it("shows the chat UI when mlx_status reports ready", async () => {
    mockCommands((cmd) =>
      cmd === "mlx_status"
        ? readyStatus
        : cmd === "detect_status"
          ? null
          : null,
    );
    const { container } = render(<App />);

    const input = await screen.findByRole("textbox");
    expect((input as HTMLInputElement).value).toBe("");
    expect(screen.getByText("Ask me anything.")).toBeDefined();
    expect(container.querySelector(".progress")).toBeNull();
    expect(container.querySelector("header .dot")?.getAttribute("data-state")).toBe("ready");
  });

  it("shows progress text while the model is starting", async () => {
    mockCommands((cmd) =>
      cmd === "mlx_status" ? startingStatus : cmd === "detect_status" ? null : null,
    );
    render(<App />);

    expect(await screen.findByText("Loading model…")).toBeDefined();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByText("Ask me anything.")).toBeNull();
  });

  it("updates the header dot state from mlx://status events", async () => {
    mockCommands((cmd) =>
      cmd === "mlx_status" ? startingStatus : cmd === "detect_status" ? null : null,
    );
    const { container } = render(<App />);
    await screen.findByText("Loading model…");

    const dot = container.querySelector("header .dot") as HTMLElement;
    expect(dot.getAttribute("data-state")).toBe("loading");

    await act(async () => {
      await emit("mlx://status", { ready: true, base_url: null, phase: "ready", detail: "" });
    });
    expect(dot.getAttribute("data-state")).toBe("ready");
    expect(dot.getAttribute("aria-label")).toBe("Ready");

    await act(async () => {
      await emit("mlx://status", { ready: false, base_url: null, phase: "failed", detail: "boom" });
    });
    expect(dot.getAttribute("data-state")).toBe("failed");
    expect(dot.getAttribute("aria-label")).toBe("Error");
  });
});

describe("App detect row", () => {
  it("renders nothing while detect_status is null (no start-button flash)", async () => {
    mockCommands((cmd) =>
      cmd === "mlx_status" ? startingStatus : cmd === "detect_status" ? null : null,
    );
    const { container } = render(<App />);

    expect(container.querySelector(".detect")).toBeNull();
    await screen.findByText("Loading model…"); // let the one-shot invokes settle
    expect(container.querySelector(".detect")).toBeNull();
    expect(screen.queryByRole("button", { name: "Detect mail app" })).toBeNull();
  });

  it("shows the Detect mail app button when phase is off and fires detect_start on click", async () => {
    const calls = mockCommands((cmd) =>
      cmd === "mlx_status" ? startingStatus : cmd === "detect_status" ? offDetect() : null,
    );
    render(<App />);
    const user = userEvent.setup();

    await user.click(await screen.findByRole("button", { name: "Detect mail app" }));
    expect(calls).toContain("detect_start");
  });

  it("shows the Open Settings button when phase is needs_permission and fires open_accessibility_settings", async () => {
    const calls = mockCommands((cmd) =>
      cmd === "mlx_status"
        ? startingStatus
        : cmd === "detect_status"
          ? needsPermissionDetect()
          : null,
    );
    render(<App />);
    const user = userEvent.setup();

    expect(screen.queryByRole("button", { name: "Detect mail app" })).toBeNull();
    await user.click(await screen.findByRole("button", { name: "Open Settings" }));
    expect(calls).toContain("open_accessibility_settings");
  });

  it("labels the row with the rounded window frame when watching and detected", async () => {
    mockCommands((cmd) =>
      cmd === "mlx_status" ? startingStatus : cmd === "detect_status" ? watchingDetect(true) : null,
    );
    render(<App />);

    expect(await screen.findByText("Mail · 395,106 1280×721")).toBeDefined();
  });

  it("labels the row 'No email client frontmost' when watching but not detected", async () => {
    mockCommands((cmd) =>
      cmd === "mlx_status" ? startingStatus : cmd === "detect_status" ? watchingDetect(false) : null,
    );
    render(<App />);

    expect(await screen.findByText("No email client frontmost")).toBeDefined();
  });
});

describe("App chat", () => {
  it("streams the reply over the Channel: deltas append, done replaces, prompt clears immediately", async () => {
    let chatPrompt: string | null = null;
    let channel: { onmessage?: (msg: ChatEvent) => void } | null = null;
    let finish!: (value: string) => void;
    const pending = new Promise<string>((resolve) => {
      finish = resolve;
    });
    mockCommands((cmd, payload) => {
      if (cmd === "mlx_status") return readyStatus;
      if (cmd === "detect_status") return null;
      if (cmd === "mlx_chat") {
        const p = payload as ChatInvokePayload;
        chatPrompt = p.prompt;
        channel = p.onEvent;
        return pending;
      }
      return null;
    });
    render(<App />);
    const input = (await screen.findByRole("textbox")) as HTMLInputElement;
    const user = userEvent.setup();

    await user.type(input, "hello{Enter}");

    expect(chatPrompt).toBe("hello");
    expect(input.value).toBe(""); // cleared before the invoke resolves

    act(() => channel?.onmessage?.({ event: "delta", data: { text: "Hel" } }));
    expect(screen.getByText("Hel").textContent).toBe("Hel");

    act(() => channel?.onmessage?.({ event: "delta", data: { text: "lo" } }));
    expect(screen.getByText("Hello").textContent).toBe("Hello");

    act(() => channel?.onmessage?.({ event: "done", data: { text: "Hello!" } }));
    expect(screen.getByText("Hello!").textContent).toBe("Hello!");

    await act(async () => {
      finish("Hello!");
    });
    expect(screen.getByText("Hello!").textContent).toBe("Hello!");
  });

  it("clears the prompt and shows the error when mlx_chat rejects with a string", async () => {
    mockCommands((cmd) => {
      if (cmd === "mlx_status") return readyStatus;
      if (cmd === "detect_status") return null;
      if (cmd === "mlx_chat") return Promise.reject("MLX server is not ready");
      return null;
    });
    render(<App />);
    const input = (await screen.findByRole("textbox")) as HTMLInputElement;
    const user = userEvent.setup();

    await user.type(input, "hi{Enter}");

    // send() clears the prompt before invoking, regardless of the outcome
    expect(input.value).toBe("");
    await waitFor(() =>
      expect(screen.getByText("MLX server is not ready")).toBeDefined(),
    );
    expect(screen.queryByText("Ask me anything.")).toBeNull();
  });

  it("does not invoke mlx_chat when Enter is pressed on an empty input", async () => {
    const calls = mockCommands((cmd) =>
      cmd === "mlx_status" ? readyStatus : cmd === "detect_status" ? null : null,
    );
    render(<App />);
    await screen.findByRole("textbox");
    const user = userEvent.setup();

    const send = screen.getByRole("button", { name: "Send" }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);

    await user.type(screen.getByRole("textbox"), "{Enter}");
    expect(calls).not.toContain("mlx_chat");
  });
});
