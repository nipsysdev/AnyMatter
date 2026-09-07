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
import { clearMocks } from "@tauri-apps/api/mocks";
import { COMMANDS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";
import ChatPanel from "./ChatPanel";
import { $mlxStatus } from "../mlx/store";
import {
  failedStatus,
  readyStatus,
  startingStatus,
} from "../mlx/fixtures";
import { $error, $greeting, $input, $phase, $reply, $sending, setInput } from "./store";
import type { AskEvent, Greeting } from "./store";

type AskInvokePayload = {
  question: string;
  onEvent: { onmessage?: (msg: AskEvent) => void };
};

beforeEach(() => {
  $mlxStatus.set(null);
  $input.set("");
  $reply.set("");
  $sending.set(false);
  $error.set(null);
  $phase.set(null);
  $greeting.set(null);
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
    expect(screen.getByText("Ask about your mail.")).toBeDefined();
    expect(container.querySelector(".progress")).toBeNull();
  });

  it("shows the idle placeholder on a non-sending panel with no reply", () => {
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);

    expect($sending.get()).toBe(false);
    expect($reply.get()).toBe("");
    expect(screen.getByText("Ask about your mail.")).toBeDefined();
    expect(screen.queryByText("…")).toBeNull();
    expect(screen.queryByText("Searching your mail…")).toBeNull();
  });

  it("shows progress text while the model is starting", () => {
    $mlxStatus.set(startingStatus);
    const { container } = render(<ChatPanel />);

    expect(screen.getByText("Loading model…")).toBeDefined();
    expect(container.querySelector(".spinner")).not.toBeNull();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByText("Ask about your mail.")).toBeNull();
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
  it("streams the reply over the Channel: searching status, deltas append, done replaces, prompt clears immediately", async () => {
    let askQuestion: string | null = null;
    let channel: { onmessage?: (msg: AskEvent) => void } | null = null;
    let finish!: (value: string) => void;
    const pending = new Promise<string>((resolve) => {
      finish = resolve;
    });
    mockCommands((cmd, payload) => {
      if (cmd === COMMANDS.ask) {
        const p = payload as AskInvokePayload;
        askQuestion = p.question;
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

    expect(askQuestion).toBe("hello");
    expect(input.value).toBe(""); // cleared before the invoke resolves
    expect(screen.getByText("…")).toBeDefined(); // no phase reported yet

    act(() =>
      channel?.onmessage?.({ event: "status", data: { phase: "searching_mail" } }),
    );
    expect(screen.getByText("Searching your mail…")).toBeDefined();
    expect(screen.queryByText("…")).toBeNull();

    act(() => channel?.onmessage?.({ event: "delta", data: { text: "Hel" } }));
    expect(screen.getByText("Hel").textContent).toBe("Hel");
    expect(screen.queryByText("Searching your mail…")).toBeNull();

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
    expect(screen.queryByText("Searching your mail…")).toBeNull();

    // focus returns to the input once the send settles
    expect(document.activeElement).toBe(input);
  });

  it("passes the question as `question` (not `prompt`) alongside the Channel", async () => {
    const captured: { payload?: AskInvokePayload } = {};
    mockCommands((cmd, p) => {
      if (cmd === COMMANDS.ask) {
        captured.payload = p as AskInvokePayload;
        return Promise.resolve("ok");
      }
      return null;
    });
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = (await screen.findByRole("textbox")) as HTMLInputElement;
    const user = userEvent.setup();

    await user.type(input, "hello{Enter}");

    expect(captured.payload?.question).toBe("hello");
    expect(captured.payload?.onEvent).toBeDefined();
    expect(Object.keys(captured.payload ?? {}).sort()).toEqual([
      "onEvent",
      "question",
    ]);
  });

  it("clears the prompt and shows the error when ask rejects with a string", async () => {
    mockCommands((cmd) => {
      if (cmd === COMMANDS.ask) return Promise.reject("store inactive");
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
      expect(screen.getByText("store inactive")).toBeDefined(),
    );
    expect(screen.queryByText("Ask about your mail.")).toBeNull();
    expect(screen.queryByText("…")).toBeNull();
    expect($sending.get()).toBe(false);

    // focus returns to the input even on the error path
    expect(document.activeElement).toBe(input);

    // typing again clears the error (setInput clears a non-null $error)
    await user.type(input, "again");
    expect(screen.queryByText("store inactive")).toBeNull();
  });

  it("does not invoke ask when Enter is pressed on an empty input", async () => {
    const calls = mockCommands(() => null);
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    await screen.findByRole("textbox");
    const user = userEvent.setup();

    const send = screen.getByRole("button", { name: "Send" }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);

    await user.type(screen.getByRole("textbox"), "{Enter}");
    expect(calls).not.toContain(COMMANDS.ask);
  });

  it("does not send when Enter confirms an IME composition (isComposing guard)", async () => {
    const calls = mockCommands(() => null);
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = (await screen.findByRole("textbox")) as HTMLInputElement;
    const user = userEvent.setup();

    await user.type(input, "hi");
    fireEvent.keyDown(input, { key: "Enter", isComposing: true });

    expect(calls).not.toContain(COMMANDS.ask);
    expect(input.value).toBe("hi");
  });

  it("sends via the Send button when the input is non-empty", async () => {
    const calls = mockCommands((cmd) =>
      cmd === COMMANDS.ask ? Promise.resolve("ok") : null,
    );
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = (await screen.findByRole("textbox")) as HTMLInputElement;
    const user = userEvent.setup();

    await user.type(input, "hi");
    await user.click(screen.getByRole("button", { name: "Send" }));

    expect(calls).toContain(COMMANDS.ask);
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

describe("ChatPanel greeting", () => {
  const greeting: Greeting = {
    examples: [
      "What's my latest conversation with Rollo about?",
      "What did Sarah send me this week?",
      "Who emailed me this week?",
    ],
    privacyLine: "AnyMatter runs fully on this Mac — your mail never leaves it.",
  };

  it("loads the greeting once ready and renders examples plus privacy line", async () => {
    mockCommands((cmd) => {
      if (cmd === COMMANDS.askGreeting) return Promise.resolve(greeting);
      return null;
    });
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);

    expect(
      await screen.findByText("What's my latest conversation with Rollo about?"),
    ).toBeDefined();
    expect(screen.getByText("What did Sarah send me this week?")).toBeDefined();
    expect(screen.getByText(greeting.privacyLine)).toBeDefined();
  });

  it("clicking an example puts it in the input", async () => {
    mockCommands((cmd) => {
      if (cmd === COMMANDS.askGreeting) return Promise.resolve(greeting);
      return null;
    });
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);

    const example = await screen.findByRole("button", {
      name: "Who emailed me this week?",
    });
    await act(async () => {
      fireEvent.click(example);
    });

    expect($input.get()).toBe("Who emailed me this week?");
    expect(
      (screen.getByRole("textbox") as HTMLInputElement).value,
    ).toBe("Who emailed me this week?");
  });

  it("keeps the plain empty state when the greeting payload is empty", async () => {
    mockCommands((cmd) => {
      if (cmd === COMMANDS.askGreeting) return Promise.resolve(null);
      return null;
    });
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);

    expect(await screen.findByText("Ask about your mail.")).toBeDefined();
    expect(screen.queryByRole("button", { name: /conversation with/ })).toBeNull();
  });

  it("keeps the plain empty state when the greeting command fails", async () => {
    mockCommands((cmd) => {
      if (cmd === COMMANDS.askGreeting) return Promise.reject("store inactive");
      return null;
    });
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);

    expect(await screen.findByText("Ask about your mail.")).toBeDefined();
    // A failed greeting never surfaces as an ask error.
    expect($error.get()).toBeNull();
  });
});
