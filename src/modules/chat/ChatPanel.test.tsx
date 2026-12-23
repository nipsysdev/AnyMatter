import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  act,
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
import { $importing } from "../account/store";
import { jobsStatus } from "../jobs/fixtures";
import { $jobs } from "../jobs/store";
import { storeStatus } from "../store/fixtures";
import { $storeStatus } from "../store/store";
import {
  failedStatus,
  readyStatus,
  startingStatus,
} from "../mlx/fixtures";
import { $error, $form, $greeting, $input, $phase, $reply, $sending, $statusText, setInput } from "./store";
import type { AskEvent, AnswerForm, FormRow, Greeting } from "./store";

type AskInvokePayload = {
  question: string;
  requestId?: number;
  onEvent: { onmessage?: (msg: AskEvent) => void };
};

// Structure-only details (banner, tail, plain-line divs) carry no role or
// accessible name; reach them through the generic-role query plus a class
// match instead of container.querySelector.
function queryByClassName(className: string): HTMLElement | null {
  return (
    screen.queryAllByRole("generic").find(
      (el) => el.classList.contains(className),
    ) ?? null
  );
}

function queryAllByClassName(className: string): HTMLElement[] {
  return screen
    .queryAllByRole("generic")
    .filter((el) => el.classList.contains(className));
}

beforeEach(() => {
  $mlxStatus.set(null);
  $importing.set(false);
  $storeStatus.set(null);
  $jobs.set(null);
  $input.set("");
  $reply.set("");
  $sending.set(false);
  $error.set(null);
  $phase.set(null);
  $statusText.set(null);
  $form.set(null);
  $greeting.set(null);
});

afterEach(() => {
  clearMocks();
});

describe("ChatPanel not-ready states", () => {
  it("shows the chat UI when the status atom is ready", () => {
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);

    const input = screen.getByRole<HTMLInputElement>("textbox");
    expect(input.value).toBe("");
    expect(screen.getByText("Ask about your mail.")).toBeDefined();
    expect(queryByClassName("progress")).toBeNull();
  });

  it("shows the idle placeholder on a non-sending panel with no reply", () => {
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);

    expect($sending.get()).toBe(false);
    expect($reply.get()).toBe("");
    expect(screen.getByText("Ask about your mail.")).toBeDefined();
    expect(screen.queryByText("…")).toBeNull();
    expect(screen.queryByText("Looking through what I know…")).toBeNull();
  });

  it("keeps the input focusable for a draft while the model is starting", () => {
    $mlxStatus.set(startingStatus);
    $input.set("draft question");
    render(<ChatPanel />);

    expect(screen.getByText("Loading model…")).toBeDefined();
    expect(screen.getByText("Ask about your mail.")).toBeDefined();
    const input = screen.getByRole<HTMLInputElement>("textbox");
    expect(input.disabled).toBe(false);
    expect(input.value).toBe("draft question");
    expect(
      screen.getByRole<HTMLButtonElement>("button", { name: "Send" }).disabled,
    ).toBe(true);
  });

  it("enables Send and refocuses when the model becomes ready", () => {
    $mlxStatus.set(startingStatus);
    $input.set("draft question");
    render(<ChatPanel />);

    screen.getByRole<HTMLInputElement>("textbox").blur();

    act(() => {
      $mlxStatus.set(readyStatus);
    });

    const input = screen.getByRole<HTMLInputElement>("textbox");
    expect(input.disabled).toBe(false);
    expect(input.matches(":focus")).toBe(true);
    expect(
      screen.getByRole<HTMLButtonElement>("button", { name: "Send" }).disabled,
    ).toBe(false);
  });

  it("ignores Enter while the model is not ready", () => {
    const calls = mockCommands(() => null);
    $mlxStatus.set(startingStatus);
    $input.set("draft question");
    render(<ChatPanel />);

    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });

    expect(calls).not.toContain(COMMANDS.ask);
    expect($input.get()).toBe("draft question");
  });

  it("keeps the draft visible and copyable when the model fails", () => {
    $mlxStatus.set(failedStatus);
    $input.set("draft question");
    render(<ChatPanel />);

    const input = screen.getByRole<HTMLInputElement>("textbox");
    expect(input.readOnly).toBe(true);
    expect(input.disabled).toBe(false);
    expect(input.value).toBe("draft question");
    expect(screen.getByText("boom")).toBeDefined();
  });

  it("suppresses the waking status line while an ask is sending", () => {
    $mlxStatus.set(startingStatus);
    $sending.set(true);
    render(<ChatPanel />);

    expect(screen.queryByText("Loading model…")).toBeNull();
  });

  it("shows the failure detail when the model failed", () => {
    $mlxStatus.set(failedStatus);
    render(<ChatPanel />);

    const failureDetail = screen.getByText("boom");
    expect(failureDetail.classList.contains("progress-text")).toBe(true);
    expect(failureDetail.classList.contains("err")).toBe(true);
    expect(screen.getByRole<HTMLInputElement>("textbox").readOnly).toBe(
      true,
    );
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
    const input = await screen.findByRole<HTMLInputElement>("textbox");
    const user = userEvent.setup();

    await user.type(input, "hello{Enter}");

    expect(askQuestion).toBe("hello");
    expect(input.value).toBe(""); // cleared before the invoke resolves
    expect(screen.getByText("…")).toBeDefined(); // no phase reported yet

    act(() => {
      channel?.onmessage?.({ event: "status", data: { phase: "searching_mail" } });
    });
    expect(screen.getByText("Looking through what I know…")).toBeDefined();
    expect(screen.queryByText("…")).toBeNull();

    act(() => {
      channel?.onmessage?.({ event: "delta", data: { text: "Hel" } });
    });
    expect(screen.getByText("Hel").textContent).toBe("Hel");
    expect(screen.queryByText("Looking through what I know…")).toBeNull();

    act(() => {
      channel?.onmessage?.({ event: "delta", data: { text: "lo" } });
    });
    expect(screen.getByText("Hello").textContent).toBe("Hello");
    expect(screen.getByText("Generating…")).toBeDefined(); // reply && sending

    act(() => {
      channel?.onmessage?.({ event: "done", data: { text: "Hello!" } });
    });
    expect(screen.getByText("Hello!").textContent).toBe("Hello!");

    act(() => {
      finish("Hello!");
    });
    // focus returns to the input once the send settles
    await waitFor(() => {
      expect(input.matches(":focus")).toBe(true);
    });
    expect(screen.getByText("Hello!").textContent).toBe("Hello!");
    expect(screen.queryByText("Generating…")).toBeNull();
    expect(screen.queryByText("Looking through what I know…")).toBeNull();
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
    const input = await screen.findByRole<HTMLInputElement>("textbox");
    const user = userEvent.setup();

    await user.type(input, "hello{Enter}");

    expect(captured.payload?.question).toBe("hello");
    expect(captured.payload?.onEvent).toBeDefined();
    expect(typeof captured.payload?.requestId).toBe("number");
    expect(
      Object.keys(captured.payload ?? {}).sort((a, b) => a.localeCompare(b)),
    ).toEqual([
      "onEvent",
      "question",
      "requestId",
    ]);
  });

  it("clears the prompt and shows the mapped error when ask rejects with an Error", async () => {
    mockCommands((cmd) => {
      if (cmd === COMMANDS.ask) return Promise.reject(new Error("store inactive"));
      return null;
    });
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = await screen.findByRole<HTMLInputElement>("textbox");
    const user = userEvent.setup();

    await user.type(input, "hi{Enter}");

    // send() clears the prompt before invoking, regardless of the outcome
    expect(input.value).toBe("");
    expect(
      await screen.findByText(
        "Your local archive isn't responding right now.",
      ),
    ).toBeDefined();
    expect(screen.getByText("Restart the app")).toBeDefined();
    expect(screen.queryByText("store inactive")).toBeNull();
    expect(screen.queryByText("Ask about your mail.")).toBeNull();
    expect(screen.queryByText("…")).toBeNull();
    expect($sending.get()).toBe(false);

    // focus returns to the input even on the error path
    expect(input.matches(":focus")).toBe(true);

    // typing again clears the error (setInput clears a non-null $error)
    await user.type(input, "again");
    expect(
      screen.queryByText("Your local archive isn't responding right now."),
    ).toBeNull();
  });

  it("does not invoke ask when Enter is pressed on an empty input", async () => {
    const calls = mockCommands(() => null);
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    await screen.findByRole("textbox");
    const user = userEvent.setup();

    const send = screen.getByRole<HTMLButtonElement>("button", { name: "Send" });
    expect(send.disabled).toBe(true);

    await user.type(screen.getByRole("textbox"), "{Enter}");
    expect(calls).not.toContain(COMMANDS.ask);
  });

  it("does not send when Enter confirms an IME composition (isComposing guard)", async () => {
    const calls = mockCommands(() => null);
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = await screen.findByRole<HTMLInputElement>("textbox");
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
    const input = await screen.findByRole<HTMLInputElement>("textbox");
    const user = userEvent.setup();

    await user.type(input, "hi");
    await user.click(screen.getByRole("button", { name: "Send" }));

    expect(calls).toContain(COMMANDS.ask);
    expect(input.value).toBe("");
  });
});

describe("ChatPanel stop", () => {
  it("cancels the in-flight ask through ask_cancel and resets the panel", async () => {
    let requestId: number | undefined;
    let emitEvent: ((msg: AskEvent) => void) | null = null;
    let finish!: (value: string) => void;
    const pending = new Promise<string>((resolve) => {
      finish = resolve;
    });
    const calls = mockCommands((cmd, payload) => {
      if (cmd === COMMANDS.ask) {
        const p = payload as AskInvokePayload;
        requestId = p.requestId;
        emitEvent = p.onEvent.onmessage ?? null;
        return pending;
      }
      return null;
    });
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = await screen.findByRole<HTMLInputElement>("textbox");
    await userEvent.setup().type(input, "slow question{Enter}");

    expect(typeof requestId).toBe("number");
    act(() => {
      emitEvent?.({ event: "delta", data: { text: "partial" } });
    });
    expect(screen.getByText("partial")).toBeDefined();
    expect(screen.getByRole("button", { name: "Stop" })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Send" })).toBeNull();

    await userEvent
      .setup()
      .click(screen.getByRole("button", { name: "Stop" }));

    expect(calls).toContain(COMMANDS.askCancel);
    expect(screen.queryByText("partial")).toBeNull(); // panel reset
    expect(screen.getByText("Ask about your mail.")).toBeDefined();
    expect($sending.get()).toBe(false);

    // Late events from the stopped ask land nowhere.
    act(() => {
      emitEvent?.({ event: "delta", data: { text: "late" } });
    });
    act(() => {
      emitEvent?.({ event: "cancelled" });
    });
    expect(screen.queryByText("late")).toBeNull();

    // The settled invoke does not clobber the clean state.
    act(() => {
      finish("");
    });
    expect(screen.getByText("Ask about your mail.")).toBeDefined();
    expect(screen.queryByText("partial")).toBeNull();
    expect(screen.getByRole("button", { name: "Send" })).toBeDefined();
  });

  it("stops on Escape while sending", async () => {
    let emitEvent: ((msg: AskEvent) => void) | null = null;
    let finish!: (value: string) => void;
    const pending = new Promise<string>((resolve) => {
      finish = resolve;
    });
    const calls = mockCommands((cmd, payload) => {
      if (cmd === COMMANDS.ask) {
        emitEvent = (payload as AskInvokePayload).onEvent.onmessage ?? null;
        return pending;
      }
      return null;
    });
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = await screen.findByRole<HTMLInputElement>("textbox");
    await userEvent.setup().type(input, "slow{Enter}");
    act(() => {
      emitEvent?.({ event: "delta", data: { text: "partial" } });
    });
    expect(screen.getByText("partial")).toBeDefined();

    fireEvent.keyDown(window, { key: "Escape" });

    expect(calls).toContain(COMMANDS.askCancel);
    expect(screen.queryByText("partial")).toBeNull();
    act(() => {
      finish("");
    });
  });

  it("maps a terse backend error to human copy with an action", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.ask
        ? Promise.reject(new Error("store inactive"))
        : null,
    );
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = await screen.findByRole<HTMLInputElement>("textbox");
    await userEvent.setup().type(input, "anything{Enter}");

    await waitFor(() => {
      expect(
        screen.getByText("Your local archive isn't responding right now."),
      ).toBeDefined();
    });
    expect(screen.getByText("Restart the app")).toBeDefined();
    expect(screen.queryByText("store inactive")).toBeNull();
  });

  it("falls back to the generic sentence for transport text", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.ask
        ? Promise.reject(
            new Error("request failed: connection reset by peer"),
          )
        : null,
    );
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = await screen.findByRole<HTMLInputElement>("textbox");
    await userEvent.setup().type(input, "anything{Enter}");

    await waitFor(() => {
      expect(
        screen.getByText(
          "Something went wrong while answering — please try again.",
        ),
      ).toBeDefined();
    });
    expect(screen.getByText("Try again")).toBeDefined();
  });

  it("ignores a stopped ask's events once a newer ask owns the panel", async () => {
    const channels: { onmessage?: (msg: AskEvent) => void }[] = [];
    const finishes: ((value: string) => void)[] = [];
    mockCommands((cmd, payload) => {
      if (cmd === COMMANDS.ask) {
        channels.push((payload as AskInvokePayload).onEvent);
        return new Promise<string>((resolve) => {
          finishes.push(resolve);
        });
      }
      return null;
    });
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = await screen.findByRole<HTMLInputElement>("textbox");
    const user = userEvent.setup();

    await user.type(input, "first{Enter}");
    act(() => {
      channels[0]?.onmessage?.({ event: "delta", data: { text: "A" } });
    });
    expect(screen.getByText("A")).toBeDefined();

    await user.click(screen.getByRole("button", { name: "Stop" }));

    await user.type(input, "second{Enter}");
    act(() => {
      channels[1]?.onmessage?.({ event: "delta", data: { text: "B" } });
    });
    expect(screen.getByText("B")).toBeDefined();
    expect(screen.queryByText("A")).toBeNull();

    // The stopped ask's late events land nowhere.
    act(() => {
      channels[0]?.onmessage?.({ event: "done", data: { text: "A!" } });
    });
    expect(screen.queryByText("A!")).toBeNull();
    expect(screen.getByText("B")).toBeDefined();

    act(() => {
      channels[1]?.onmessage?.({ event: "done", data: { text: "B!" } });
    });
    act(() => {
      finishes[0]?.("");
      finishes[1]?.("B!");
    });
    expect(screen.getByText("B!")).toBeDefined();
  });
});

describe("chat store setInput", () => {
  it("clears a non-null $error but leaves a null one untouched", () => {
    $error.set({ sentence: "boom", action: null });
    setInput("hello");
    expect($input.get()).toBe("hello");
    expect($error.get()).toBeNull();

    setInput("world");
    expect($input.get()).toBe("world");
    expect($error.get()).toBeNull();
  });
});

describe("ChatPanel answer forms", () => {
  // 2026-09-12T12:00:00Z — mid-day UTC keeps the local date stable on
  // dev/CI hosts (UTC-11 through UTC+11).
  const ROW_DATE_UNIX_S = 1_789_214_400;
  const FR_DATE = "12 sept. 2026";

  function startAsk(): {
    emit: (msg: AskEvent) => void;
    finish: (value: string) => void;
  } {
    let emitEvent: ((msg: AskEvent) => void) | null = null;
    let finish!: (value: string) => void;
    const pending = new Promise<string>((resolve) => {
      finish = resolve;
    });
    mockCommands((cmd, payload) => {
      if (cmd === COMMANDS.ask) {
        emitEvent = (payload as AskInvokePayload).onEvent.onmessage ?? null;
        return pending;
      }
      return null;
    });
    return {
      emit: (msg: AskEvent) => {
        emitEvent?.(msg);
      },
      finish,
    };
  }

  async function beginAsk(question: string) {
    const io = startAsk();
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);
    const input = await screen.findByRole<HTMLInputElement>("textbox");
    await userEvent.setup().type(input, `${question}{Enter}`);
    return io;
  }

  function form(overrides?: Partial<AnswerForm>): AnswerForm {
    return {
      outcome: "answered",
      lang: "en",
      tool: null,
      rows: [],
      counts: null,
      plainText: null,
      notes: [],
      droppedRows: 0,
      ...overrides,
    };
  }

  it("renders rows from a Form event (fr dates) in place of the legacy done text", async () => {
    const io = await beginAsk("messages de Sarah");
    const legacy = "Sarah Kinney — Compte rendu (2026-09-12)\nRapport";

    act(() => {
      io.emit({ event: "status", data: { phase: "searching_mail" } });
    });
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            lang: "fr",
            rows: [
              {
                kind: "message",
                senderDisplay: "Sarah Kinney",
                senderAddress: "sarah.kinney@northlight.example",
                subject: "Compte rendu",
                dateUnixS: ROW_DATE_UNIX_S,
              },
              { kind: "message", subject: "Rapport", senderDisplay: null, senderAddress: null, dateUnixS: null },
            ],
          }),
        },
      });
    });
    expect(screen.getByText("Sarah Kinney")).toBeDefined();
    expect(screen.getByText("Compte rendu")).toBeDefined();
    expect(screen.getByText(FR_DATE)).toBeDefined();
    // the sender address rides along as a subtle secondary detail
    expect(
      screen.getByText("sarah.kinney@northlight.example"),
    ).toBeDefined();
    // sender-less row: the French fallback label stands in
    expect(screen.getByText("expéditeur inconnu")).toBeDefined();
    expect(screen.getByText("Rapport")).toBeDefined();

    act(() => {
      io.emit({ event: "done", data: { text: legacy } });
    });
    expect(screen.queryByText(legacy)).toBeNull(); // the form replaces the bridge text
    expect(screen.getByText("Sarah Kinney")).toBeDefined();

    act(() => {
      io.finish(legacy);
    });
    expect(screen.getByText(FR_DATE)).toBeDefined();
    expect(screen.queryByText("Generating…")).toBeNull();
  });

  it("renders the count line from typed fields (en)", async () => {
    const io = await beginAsk("how many from Sarah this week");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            tool: "count_mail",
            counts: { total: 12, unread: 3, sender: "Sarah", to: null, sinceDays: 7, unreadOnly: false, mailbox: null },
          }),
        },
      });
    });
    expect(
      screen.getByText("From Sarah, 12 messages, 3 unread, (last 7 days)"),
    ).toBeDefined();

    act(() => {
      io.emit({
        event: "done",
        data: { text: "From Sarah: 12 messages (3 unread) in your indexed mail. (last 7 days)" },
      });
    });
    act(() => {
      io.finish("done");
    });
  });

  it("renders the count line from typed fields (fr, unreadOnly + to)", async () => {
    const io = await beginAsk("non lus pour Marc");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            lang: "fr",
            tool: "count_mail",
            counts: { total: 2, unread: 2, sender: null, to: "Marc", sinceDays: null, unreadOnly: true, mailbox: null },
          }),
        },
      });
    });
    expect(screen.getByText("À Marc, 2 non lus")).toBeDefined();

    act(() => {
      io.emit({ event: "done", data: { text: "À Marc : 2 non lus sur 2 messages dans votre messagerie indexée." } });
    });
    act(() => {
      io.finish("done");
    });
  });

  it("restates the scoped mailbox and the zero-unread clause (en)", async () => {
    const io = await beginAsk("how many did I send this month");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            tool: "count_mail",
            counts: { total: 4, unread: 0, sender: null, to: null, sinceDays: 30, unreadOnly: false, mailbox: "sent" },
          }),
        },
      });
    });
    expect(
      screen.getByText("4 messages, 0 unread, in your sent mail, (last 30 days)"),
    ).toBeDefined();

    act(() => {
      io.finish("done");
    });
  });

  it("prints the address once when senderDisplay fell back to the address", async () => {
    const io = await beginAsk("messages from sarah");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            rows: [
              {
                kind: "message",
                subject: "Hello",
                senderDisplay: "sarah@northlight.example",
                senderAddress: "sarah@northlight.example",
                dateUnixS: null,
              },
            ],
          }),
        },
      });
    });
    expect(
      screen.queryAllByText("sarah@northlight.example"),
    ).toHaveLength(1);

    act(() => {
      io.emit({ event: "done", data: { text: "done" } });
    });
    act(() => {
      io.finish("done");
    });
  });

  it("renders the backend generating text instead of the hardcoded fallback", async () => {
    const io = await beginAsk("raconte-moi une blague");
    act(() => {
      io.emit({
        event: "status",
        data: { phase: "generating", text: "Génération…" },
      });
    });
    act(() => {
      io.emit({ event: "delta", data: { text: "Voilà" } });
    });
    expect(screen.getByText("Génération…")).toBeDefined();
    expect(screen.queryByText("Generating…")).toBeNull();

    act(() => {
      io.emit({ event: "done", data: { text: "Voilà !" } });
    });
    act(() => {
      io.finish("Voilà !");
    });
  });

  it("renders the localized no-subject fallback by form lang", async () => {
    const io = await beginAsk("recent messages");
    const noSubjectRow: FormRow = {
      kind: "message",
      subject: null,
      senderDisplay: "Sarah",
      senderAddress: null,
      dateUnixS: null,
    };
    act(() => {
      io.emit({ event: "form", data: { form: form({ rows: [noSubjectRow] }) } });
    });
    expect(screen.getByText("(no subject)")).toBeDefined();
    expect(screen.queryByText("(sans objet)")).toBeNull();

    act(() => {
      io.emit({
        event: "form",
        data: { form: form({ lang: "fr", rows: [noSubjectRow] }) },
      });
    });
    expect(screen.getByText("(sans objet)")).toBeDefined();
    expect(screen.queryByText("(no subject)")).toBeNull();

    act(() => {
      io.emit({ event: "done", data: { text: "done" } });
    });
    act(() => {
      io.finish("done");
    });
  });

  it("shows the backend Done sentence in the quiet card on no_match", async () => {
    const io = await beginAsk("anything about project zeta");
    const sentence = "I don't have anything on that.";
    act(() => {
      io.emit({
        event: "form",
        data: { form: form({ outcome: "no_match", tool: "search_mail" }) },
      });
    });
    expect(screen.queryByText(sentence)).toBeNull(); // sentence only arrives with Done

    act(() => {
      io.emit({ event: "done", data: { text: sentence } });
    });
    expect(
      screen.getByText(sentence).classList.contains("answer-quiet"),
    ).toBe(true);

    act(() => {
      io.finish(sentence);
    });
    expect(screen.getByText(sentence)).toBeDefined();
  });

  it("clears the form when the next ask runs the plain delta path", async () => {
    const io = await beginAsk("first");
    act(() => {
      io.emit({
        event: "form",
        data: { form: form({ rows: [{ kind: "message", subject: "Old answer", senderDisplay: null, senderAddress: null, dateUnixS: null }] }) },
      });
    });
    act(() => {
      io.emit({ event: "done", data: { text: "Old answer" } });
    });
    act(() => {
      io.finish("Old answer");
    });
    expect(screen.getByText("Old answer")).toBeDefined();

    // one panel, second ask: only the mock is swapped, no re-render
    const io2 = startAsk();
    const input = await screen.findByRole<HTMLInputElement>("textbox");
    await userEvent.setup().type(input, "second{Enter}");
    expect(screen.queryByText("Old answer")).toBeNull(); // reset per ask
    act(() => {
      io2.emit({ event: "status", data: { phase: "generating" } });
    });
    act(() => {
      io2.emit({ event: "delta", data: { text: "Hi!" } });
    });
    expect(screen.getByText("Hi!")).toBeDefined();
    act(() => {
      io2.emit({ event: "done", data: { text: "Hi!" } });
    });
    act(() => {
      io2.finish("Hi!");
    });
    expect(screen.getByText("Hi!")).toBeDefined();
    expect(screen.queryByText("Old answer")).toBeNull();
  });

  it("surfaces the backend Status text while pending, before any delta", async () => {
    const io = await beginAsk("qui m'a écrit");
    act(() => {
      io.emit({
        event: "status",
        data: { phase: "searching_mail", text: "Je parcours ce que je sais…" },
      });
    });
    expect(screen.getByText("Je parcours ce que je sais…")).toBeDefined();
    expect(screen.queryByText("Looking through what I know…")).toBeNull(); // backend text wins over the fallback

    act(() => {
      io.emit({ event: "delta", data: { text: "Voilà" } });
    });
    expect(screen.getByText("Voilà")).toBeDefined();
    // the status text leaves the response area but keeps labeling
    // the generating strip while the stream continues
    expect(screen.getAllByText("Je parcours ce que je sais…")).toHaveLength(1);
    expect(screen.getByRole("status").textContent).toBe(
      "Je parcours ce que je sais…",
    );

    act(() => {
      io.emit({ event: "done", data: { text: "Voilà !" } });
    });
    act(() => {
      io.finish("Voilà !");
    });
    expect(screen.getByText("Voilà !")).toBeDefined();
  });

  it("renders sender-list person rows with name, message count, and latest subject (en)", async () => {
    const io = await beginAsk("who emailed me");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            tool: "list_senders",
            rows: [
              {
                kind: "person",
                senderDisplay: "Noa Sender",
                senderAddress: "noa@humans.example",
                subject: "Loft plans",
                dateUnixS: ROW_DATE_UNIX_S,
                messageCount: 3,
              },
              {
                kind: "person",
                senderDisplay: "Bare Sender",
                senderAddress: "bare@humans.example",
                subject: null,
                dateUnixS: null,
                messageCount: 1,
              },
            ],
          }),
        },
      });
    });
    expect(screen.getByText("Noa Sender")).toBeDefined();
    expect(screen.getByText("3 messages")).toBeDefined();
    expect(screen.getByText("Loft plans")).toBeDefined();
    expect(screen.getByText("noa@humans.example")).toBeDefined();
    expect(screen.getByText("Sep 12, 2026")).toBeDefined();
    expect(screen.getByText("1 message")).toBeDefined(); // singular count
    expect(screen.getByText("(no subject)")).toBeDefined(); // empty latest subject

    act(() => {
      io.emit({ event: "done", data: { text: "bridge text" } });
    });
    act(() => {
      io.finish("bridge text");
    });
  });

  it("renders person rows in French with the same count spelling and a fr date", async () => {
    const io = await beginAsk("qui m'a écrit");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            lang: "fr",
            tool: "list_senders",
            rows: [
              {
                kind: "person",
                senderDisplay: "Noa Sender",
                senderAddress: "noa@humans.example",
                subject: "Loft plans",
                dateUnixS: ROW_DATE_UNIX_S,
                messageCount: 3,
              },
            ],
          }),
        },
      });
    });
    expect(screen.getByText("3 messages")).toBeDefined(); // "messages" spells the same in fr
    expect(screen.getByText(FR_DATE)).toBeDefined();

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
  });

  it("renders a note line attached under its row only", async () => {
    const io = await beginAsk("who emailed me about the loft");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            tool: "list_senders",
            rows: [
              { kind: "person", senderDisplay: "Noa Sender", senderAddress: null, subject: "Loft plans", dateUnixS: null, messageCount: 3 },
              { kind: "person", senderDisplay: "Bare Sender", senderAddress: null, subject: null, dateUnixS: null, messageCount: 1 },
            ],
            notes: [{ rowIndex: 1, text: "writes about the loft" }],
          }),
        },
      });
    });
    // two rows plus one note line, in document order inside the single list
    const items = screen.getAllByRole("listitem");
    expect(items).toHaveLength(3);
    expect(items[1]?.classList.contains("answer-row")).toBe(true);
    expect(items[1]?.textContent).toContain("Bare Sender");
    expect(items[2]?.classList.contains("answer-row-note")).toBe(true);
    expect(items[2]?.textContent).toBe("writes about the loft");

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
  });

  it("renders the dropped-rows caveat only when rows were dropped", async () => {
    const io = await beginAsk("who emailed me about the loft");
    const rows = [
      { kind: "person" as const, senderDisplay: "Noa Sender", senderAddress: null, subject: "Loft plans", dateUnixS: null, messageCount: 3 },
    ];
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            tool: "list_senders",
            rows,
            droppedRows: 2,
          }),
        },
      });
    });
    expect(
      screen.getByText("2 invalid entries in the model's reply were discarded."),
    ).toBeDefined();

    // zero drops (the plain path): no caveat anywhere
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({ tool: "list_senders", rows, droppedRows: 0 }),
        },
      });
    });
    expect(
      screen.queryByText("2 invalid entries in the model's reply were discarded."),
    ).toBeNull();

    // the singular count spells its own sentence
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({ tool: "list_senders", rows, droppedRows: 1 }),
        },
      });
    });
    expect(
      screen.getByText("1 invalid entry in the model's reply was discarded."),
    ).toBeDefined();

    // fr restates the fr sentences, singular and plural
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({ lang: "fr", tool: "list_senders", rows, droppedRows: 1 }),
        },
      });
    });
    expect(
      screen.getByText(
        "1 entrée non valide dans la réponse du modèle a été ignorée.",
      ),
    ).toBeDefined();

    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({ lang: "fr", tool: "list_senders", rows, droppedRows: 2 }),
        },
      });
    });
    expect(
      screen.getByText(
        "2 entrées non valides dans la réponse du modèle ont été ignorées.",
      ),
    ).toBeDefined();

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
  });

  it("renders the narrowed path's window line and filtered-picks note from plainText", async () => {
    const io = await beginAsk("who emailed me about the loft");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            tool: "list_senders",
            rows: [
              { kind: "person" as const, senderDisplay: "Noa Sender", senderAddress: null, subject: "Loft plans", dateUnixS: null, messageCount: 3 },
            ],
            plainText:
              "People who wrote to you in the last 14 days.\n1 off-topic row was filtered from the picks.",
          }),
        },
      });
    });
    expect(
      screen.getByText("People who wrote to you in the last 14 days."),
    ).toBeDefined();
    expect(
      screen.getByText("1 off-topic row was filtered from the picks."),
    ).toBeDefined();

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
  });

  it("marks group members with the adjacency cue, never the first member", async () => {
    const io = await beginAsk("who emailed me");
    const person = (display: string, group: number) => ({
      kind: "person" as const,
      senderDisplay: display,
      senderAddress: null,
      subject: null,
      dateUnixS: null,
      messageCount: 1,
      group,
    });
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            tool: "list_senders",
            rows: [
              person("Alice Aster", 0),
              person("alice  aster.", 0),
              person("Bob Brier", 1),
            ],
          }),
        },
      });
    });
    const groupItems = screen.getAllByRole("listitem");
    // first group member bare, second marked; a new group starts bare
    expect(
      groupItems.map((el) => el.classList.contains("answer-row-grouped")),
    ).toEqual([false, true, false]);
    expect(
      groupItems.every((el) => el.classList.contains("answer-row")),
    ).toBe(true);

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
  });

  it("renders the plain sender list as rows plus the lead and automated tails", async () => {
    const io = await beginAsk("who emailed me");
    const lead = "1 person wrote to you in the last 14 days.";
    const tail =
      "Plus automated mail: service@brand.example ×5, noreply@machines.example ×2.";
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            tool: "list_senders",
            rows: [
              { kind: "person", senderDisplay: "Noa Sender", senderAddress: null, subject: "Loft plans", dateUnixS: null, messageCount: 3 },
            ],
            plainText: `${lead}\n${tail}`,
          }),
        },
      });
    });
    expect(screen.getByText("Noa Sender")).toBeDefined();
    expect(screen.getByText("3 messages")).toBeDefined();
    expect(screen.getByText(lead)).toBeDefined(); // the lead rides plain_text
    expect(screen.getByText(tail)).toBeDefined(); // the tail rides plain_text
    expect(
      screen.queryByText("1 invalid entry in the model's reply was discarded."),
    ).toBeNull(); // plain path drops nothing

    act(() => {
      io.emit({ event: "done", data: { text: tail } });
    });
    act(() => {
      io.finish(tail);
    });
  });

  it("keeps message rows byte-identical (regression pin)", async () => {
    const io = await beginAsk("messages from sarah");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            rows: [
              {
                kind: "message",
                senderDisplay: "Sarah Kinney",
                senderAddress: "sarah.kinney@northlight.example",
                subject: "Compte rendu",
                dateUnixS: ROW_DATE_UNIX_S,
              },
            ],
          }),
        },
      });
    });
    // slice-1 message-row DOM: no count, note, group cue, or tail
    expect(screen.getByRole("listitem").outerHTML).toBe(
      '<li class="answer-row"><div class="answer-row-main"><span class="answer-row-who">Sarah Kinney</span><span class="answer-row-address">sarah.kinney@northlight.example</span><span class="answer-row-subject">Compte rendu</span></div><span class="answer-row-date">Sep 12, 2026</span></li>',
    );
    expect(screen.getByRole("listitem").classList.contains("answer-row")).toBe(
      true,
    );
    expect(screen.queryAllByRole("listitem")).toHaveLength(1);
    expect(screen.queryByText(/^\d+ messages?$/)).toBeNull();
    expect(queryByClassName("answer-tail")).toBeNull();

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
  });

  it("renders plain text alone when the form has no rows", async () => {
    const io = await beginAsk("who emailed me");
    const tail = "Plus automated mail: service@brand.example ×5.";
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({ tool: "list_senders", rows: [], plainText: tail }),
        },
      });
    });
    expect(queryByClassName("answer-plain")?.textContent).toBe(tail);

    // a multi-line plain text renders one div per line
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            tool: "list_senders",
            rows: [],
            plainText: "0 people wrote to you in the last 14 days.\n" + tail,
          }),
        },
      });
    });
    expect(
      queryAllByClassName("answer-plain").map((el) => el.textContent),
    ).toEqual(["0 people wrote to you in the last 14 days.", tail]);

    act(() => {
      io.emit({ event: "done", data: { text: tail } });
    });
    act(() => {
      io.finish(tail);
    });
  });

  it("renders a typed date value line above the rows", async () => {
    const io = await beginAsk("when is the delivery");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            rows: [
              {
                kind: "message",
                senderDisplay: "Sarah Kinney",
                senderAddress: null,
                subject: "Planning",
                dateUnixS: null,
              },
            ],
            value: { kind: "date", date: "2026-11-15" },
          }),
        },
      });
    });
    expect(queryByClassName("answer-value")?.textContent).toBe("Nov 15, 2026");

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
  });

  it("renders a typed number value line above the rows", async () => {
    const io = await beginAsk("what is the invoice amount");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            rows: [
              {
                kind: "message",
                senderDisplay: "Ledgerly",
                senderAddress: null,
                subject: "Invoice",
                dateUnixS: null,
              },
            ],
            value: { kind: "number", number: 1450 },
          }),
        },
      });
    });
    expect(queryByClassName("answer-value")?.textContent).toBe("1,450");

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
  });

  it("renders a typed text value line, quoted, above the rows", async () => {
    const io = await beginAsk("what did the contract say");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            rows: [
              {
                kind: "message",
                senderDisplay: "Sarah Kinney",
                senderAddress: null,
                subject: "Contract",
                dateUnixS: null,
              },
            ],
            value: { kind: "text", text: "Delivery before the holidays" },
          }),
        },
      });
    });
    expect(queryByClassName("answer-value")?.textContent).toBe(
      '"Delivery before the holidays"',
    );

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
  });

  it("renders a value-only form as just its typed date line", async () => {
    const io = await beginAsk("when is the delivery");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            tool: "lookup_facts",
            rows: [],
            value: { kind: "date", date: "2026-11-15" },
          }),
        },
      });
    });
    expect(queryByClassName("answer-value")?.textContent).toBe("Nov 15, 2026");
    expect(screen.queryByRole("listitem")).toBeNull();
    expect(queryByClassName("answer-plain")).toBeNull();
    expect(queryByClassName("answer-tail")).toBeNull();

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
    expect(queryByClassName("answer-value")?.textContent).toBe("Nov 15, 2026");
  });

  it("renders a value-only form's provenance note under its typed line", async () => {
    const io = await beginAsk("when is the delivery");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            tool: "lookup_facts",
            rows: [],
            value: { kind: "date", date: "2026-11-15" },
            notes: [
              { rowIndex: 0, text: "deadline · from “Delivery plan” (Nov 1, 2026)" },
            ],
          }),
        },
      });
    });
    expect(queryByClassName("answer-value")?.textContent).toBe("Nov 15, 2026");
    const items = screen.getAllByRole("listitem");
    expect(items).toHaveLength(1);
    expect(items[0]?.classList.contains("answer-row-note")).toBe(true);
    expect(items[0]?.textContent).toBe(
      "deadline · from “Delivery plan” (Nov 1, 2026)",
    );

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
  });

  it("formats a value-only amount with locale digit grouping", async () => {
    const io = await beginAsk("what is the invoice amount");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            tool: "lookup_facts",
            rows: [],
            value: { kind: "number", number: 1450 },
          }),
        },
      });
    });
    expect(queryByClassName("answer-value")?.textContent).toBe("1,450");

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
  });

  it("renders a value-only form in the form lang (fr date)", async () => {
    const io = await beginAsk("quand est la livraison");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            lang: "fr",
            tool: "lookup_facts",
            rows: [],
            value: { kind: "date", date: "2026-09-12" },
          }),
        },
      });
    });
    expect(queryByClassName("answer-value")?.textContent).toBe(FR_DATE);

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
  });

  it("renders no value line while the form carries none", async () => {
    const io = await beginAsk("messages from sarah");
    act(() => {
      io.emit({
        event: "form",
        data: {
          form: form({
            rows: [
              {
                kind: "message",
                senderDisplay: "Sarah Kinney",
                senderAddress: null,
                subject: "Planning",
                dateUnixS: null,
              },
            ],
          }),
        },
      });
    });
    expect(screen.getByText("Sarah Kinney")).toBeDefined();
    expect(queryByClassName("answer-value")).toBeNull();

    act(() => {
      io.emit({ event: "done", data: { text: "bridge" } });
    });
    act(() => {
      io.finish("bridge");
    });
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
    fireEvent.click(example);

    expect($input.get()).toBe("Who emailed me this week?");
    expect(
      screen.getByRole<HTMLInputElement>("textbox").value,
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
      if (cmd === COMMANDS.askGreeting) {
        return Promise.reject(new Error("store inactive"));
      }
      return null;
    });
    $mlxStatus.set(readyStatus);
    render(<ChatPanel />);

    expect(await screen.findByText("Ask about your mail.")).toBeDefined();
    // A failed greeting never surfaces as an ask error.
    expect($error.get()).toBeNull();
  });
});

describe("chat busy hint", () => {
  const HINT = "Still reading your mail — answers may be incomplete";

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

  // The breathing lives in CSS, where the media query applies; the
  // assertion stays at stylesheet level — the shipped file must still
  // hold still under reduced motion.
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

  // Centering and the gap to the input row are layout concerns, so
  // the assertion stays at stylesheet level: the hint must be
  // centered and spaced with the app's 8px related-group value (the
  // answer value/tail lines), not a section gap.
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
