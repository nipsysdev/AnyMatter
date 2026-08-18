import { afterEach, beforeEach, describe, expect, it } from "vitest";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { COMMANDS } from "../ipc";
import ChatPanel from "./ChatPanel";
import { $mlxStatus, type MlxStatus } from "../mlx/store";
import { $error, $input, $reply, $sending, setInput } from "./store";
import type { ChatEvent } from "./store";

type ChatInvokePayload = {
  prompt: string;
  onEvent: { onmessage?: (msg: ChatEvent) => void };
};

const readyStatus: MlxStatus = {
  ready: true,
  baseUrl: "http://127.0.0.1:8787",
  phase: "ready",
  detail: "",
};

const startingStatus: MlxStatus = {
  ready: false,
  baseUrl: null,
  phase: "starting",
  detail: "Loading model…",
};

const failedStatus: MlxStatus = {
  ready: false,
  baseUrl: null,
  phase: "failed",
  detail: "boom",
};

// mockIPC wrapper that records every non-event command that reaches the mock.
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

beforeEach(() => {
  $mlxStatus.set(null);
  $input.set("");
  $reply.set("");
  $sending.set(false);
  $error.set(null);
});

afterEach(() => {
  cleanup();
  clearMocks();
});

describe("ChatPanel not-ready states", () => {
  it("shows the chat UI when the status atom is ready", () => {
    $mlxStatus.set(readyStatus);
    const { container } = render(<ChatPanel />);

    const input = screen.getByRole("textbox");
    expect((input as HTMLInputElement).value).toBe("");
    expect(screen.getByText("Ask me anything.")).toBeDefined();
    expect(container.querySelector(".progress")).toBeNull();
  });

  it("shows progress text while the model is starting", () => {
    $mlxStatus.set(startingStatus);
    const { container } = render(<ChatPanel />);

    expect(screen.getByText("Loading model…")).toBeDefined();
    expect(container.querySelector(".spinner")).not.toBeNull();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByText("Ask me anything.")).toBeNull();
  });

  it("shows the failure detail when the model failed", () => {
    $mlxStatus.set(failedStatus);
    const { container } = render(<ChatPanel />);

    expect(
      container.querySelector(".progress-text.err")?.textContent,
    ).toBe("boom");
    expect(screen.queryByRole("textbox")).toBeNull();
  });
});

describe("ChatPanel send", () => {
  it("streams the reply over the Channel: deltas append, done replaces, prompt clears immediately", async () => {
    let chatPrompt: string | null = null;
    let channel: { onmessage?: (msg: ChatEvent) => void } | null = null;
    let finish!: (value: string) => void;
    const pending = new Promise<string>((resolve) => {
      finish = resolve;
    });
    mockCommands((cmd, payload) => {
      if (cmd === COMMANDS.mlxChat) {
        const p = payload as ChatInvokePayload;
        chatPrompt = p.prompt;
        channel = p.onEvent;
        return pending;
      }
      return null;
    });
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = (await screen.findByRole("textbox")) as HTMLInputElement;
    const user = userEvent.setup();

    await user.type(input, "hello{Enter}");

    expect(chatPrompt).toBe("hello");
    expect(input.value).toBe(""); // cleared before the invoke resolves
    expect(screen.getByText("…")).toBeDefined(); // sending hint, no reply yet

    act(() => channel?.onmessage?.({ event: "delta", data: { text: "Hel" } }));
    expect(screen.getByText("Hel").textContent).toBe("Hel");

    act(() => channel?.onmessage?.({ event: "delta", data: { text: "lo" } }));
    expect(screen.getByText("Hello").textContent).toBe("Hello");
    expect(screen.getByText("Generating…")).toBeDefined(); // reply && sending

    act(() => channel?.onmessage?.({ event: "done", data: { text: "Hello!" } }));
    expect(screen.getByText("Hello!").textContent).toBe("Hello!");

    await act(async () => {
      finish("Hello!");
    });
    expect(screen.getByText("Hello!").textContent).toBe("Hello!");
    expect(screen.queryByText("Generating…")).toBeNull();

    // focus returns to the input once the send settles
    expect(document.activeElement).toBe(input);
  });

  it("clears the prompt and shows the error when mlx_chat rejects with a string", async () => {
    mockCommands((cmd) => {
      if (cmd === COMMANDS.mlxChat) return Promise.reject("MLX server is not ready");
      return null;
    });
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = (await screen.findByRole("textbox")) as HTMLInputElement;
    const user = userEvent.setup();

    await user.type(input, "hi{Enter}");

    // send() clears the prompt before invoking, regardless of the outcome
    expect(input.value).toBe("");
    await waitFor(() =>
      expect(screen.getByText("MLX server is not ready")).toBeDefined(),
    );
    expect(screen.queryByText("Ask me anything.")).toBeNull();

    // focus returns to the input even on the error path
    expect(document.activeElement).toBe(input);

    // typing again clears the error (setInput clears a non-null $error)
    await user.type(input, "again");
    expect(screen.queryByText("MLX server is not ready")).toBeNull();
  });

  it("does not invoke mlx_chat when Enter is pressed on an empty input", async () => {
    const calls = mockCommands(() => null);
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    await screen.findByRole("textbox");
    const user = userEvent.setup();

    const send = screen.getByRole("button", { name: "Send" }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);

    await user.type(screen.getByRole("textbox"), "{Enter}");
    expect(calls).not.toContain(COMMANDS.mlxChat);
  });

  it("does not send when Enter confirms an IME composition (isComposing guard)", async () => {
    const calls = mockCommands(() => null);
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = (await screen.findByRole("textbox")) as HTMLInputElement;
    const user = userEvent.setup();

    await user.type(input, "hi");
    fireEvent.keyDown(input, { key: "Enter", isComposing: true });

    expect(calls).not.toContain(COMMANDS.mlxChat);
    expect(input.value).toBe("hi");
  });

  it("sends via the Send button when the input is non-empty", async () => {
    const calls = mockCommands((cmd) =>
      cmd === COMMANDS.mlxChat ? Promise.resolve("ok") : null,
    );
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = (await screen.findByRole("textbox")) as HTMLInputElement;
    const user = userEvent.setup();

    await user.type(input, "hi");
    await user.click(screen.getByRole("button", { name: "Send" }));

    expect(calls).toContain(COMMANDS.mlxChat);
    expect(input.value).toBe("");
  });
});

describe("chat store setInput", () => {
  it("clears a non-null $error but leaves a null one untouched", () => {
    $error.set("boom");
    setInput("hello");
    expect($input.get()).toBe("hello");
    expect($error.get()).toBeNull();

    setInput("world");
    expect($input.get()).toBe("world");
    expect($error.get()).toBeNull();
  });
});
