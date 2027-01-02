import { atom } from "nanostores";
import { Channel, invoke } from "@tauri-apps/api/core";
import { COMMANDS, toError } from "../ipc";
import { describeAskError, type AskErrorCopy } from "./errors";

export type AskPhase = "searching_mail" | "generating";

// Typed mirror of the Rust AnswerForm contract (ask/form.rs,
// camelCase). Rust serializes every field (no skip), absent options
// as explicit null — so all fields are required here, never
// optional-undefined. Exception: messageCount and group (and the
// FormValue payloads) use serde skip_serializing_if, so they are
// absent (not null) when unset and stay optional.
export type FormRowKind = "message" | "person" | "conversation";

export type FormRow = {
  kind: FormRowKind;
  subject: string | null;
  senderDisplay: string | null;
  senderAddress: string | null;
  dateUnixS: number | null;
  messageCount?: number;
  group?: number;
};

export type CountBreakdown = {
  total: number;
  unread: number;
  sender: string | null;
  to: string | null;
  sinceDays: number | null;
  unreadOnly: boolean;
  mailbox: string | null;
};

export type AnswerOutcome =
  | "answered"
  | "no_tool"
  | "no_match"
  | "undecided"
  | "unavailable";

export type AnswerLang = "en" | "fr";

export type FormValueKind = "date" | "number" | "text";

// One typed answer value: only the payload matching kind is ever
// set; the date rides as an ISO "YYYY-MM-DD" string.
export type FormValue = {
  kind: FormValueKind;
  date?: string;
  number?: number;
  text?: string;
};

export type AnswerForm = {
  outcome: AnswerOutcome;
  lang: AnswerLang;
  tool: string | null;
  rows: FormRow[];
  counts: CountBreakdown | null;
  plainText: string | null;
  notes: { rowIndex: number; text: string }[];
  droppedRows: number;
  value?: FormValue;
};

export type AskEvent =
  | { event: "status"; data: { phase: AskPhase; text?: string } }
  | { event: "delta"; data: { text: string } }
  | { event: "form"; data: { form: AnswerForm } }
  | { event: "done"; data: { text: string } }
  | { event: "cancelled" };

export type Greeting = {
  examples: string[];
  privacyLine: string;
};

export const $input = atom("");
export const $reply = atom("");
export const $sending = atom(false);
export const $error = atom<AskErrorCopy | null>(null);
export const $phase = atom<AskPhase | null>(null);
export const $statusText = atom<string | null>(null);
export const $form = atom<AnswerForm | null>(null);
export const $greeting = atom<Greeting | null>(null);
export const $answeredRequestId = atom<number | null>(null);

// The ask that owns the panel: its id gates every event and the
// completion path, so a stopped ask's late events and errors land
// nowhere. Null when nothing is in flight. Ids seed randomly per
// window lifetime: a reload effectively never reuses an id whose
// cancel tombstone still lives backend-side.
let activeRequest: number | null = null;
const seedBuffer = crypto.getRandomValues(new Uint32Array(1));
let requestSeq = (seedBuffer[0] ?? 0) % 2 ** 31;

export function setInput(v: string): void {
  $input.set(v);
  if ($error.get()) $error.set(null);
}

/// One-shot on mount; a null/failed result keeps the plain empty
/// state. Contact names render in-process and never reach logs.
export async function loadGreeting(): Promise<void> {
  try {
    const greeting = await invoke<Greeting | null>(COMMANDS.askGreeting);
    if (greeting?.examples.length) $greeting.set(greeting);
  } catch {
    // A dead greeting is cosmetic: the empty state stays.
  }
}

function resetAnswerState(): void {
  $error.set(null);
  $reply.set("");
  $phase.set(null);
  $statusText.set(null);
  $form.set(null);
  $answeredRequestId.set(null);
}

export async function send(): Promise<void> {
  const question = $input.get().trim();
  if (!question || $sending.get()) return;
  setInput("");
  $sending.set(true);
  resetAnswerState();
  const requestId = ++requestSeq;
  activeRequest = requestId;
  $answeredRequestId.set(requestId);
  const onEvent = new Channel<AskEvent>();
  onEvent.onmessage = (msg) => {
    if (activeRequest !== requestId) return;
    switch (msg.event) {
      case "status":
        $phase.set(msg.data.phase);
        $statusText.set(msg.data.text ?? null);
        break;
      case "delta":
        $reply.set($reply.get() + msg.data.text);
        break;
      case "form":
        $form.set(msg.data.form);
        break;
      case "done":
        $reply.set(msg.data.text);
        $phase.set(null);
        $statusText.set(null);
        break;
      case "cancelled":
        // Terminal, and stop() already reset the panel — nothing to do.
        break;
    }
  };
  try {
    await invoke<string>(COMMANDS.ask, { question, onEvent, requestId });
  } catch (e) {
    if (activeRequest === requestId) {
      $error.set(describeAskError(toError(e)));
    }
  } finally {
    if (activeRequest === requestId) {
      activeRequest = null;
      $sending.set(false);
      $phase.set(null);
      $statusText.set(null);
    }
  }
}

/// Stop the in-flight ask: the panel resets immediately, the request's
/// remaining events and errors are ignored, and the backend aborts the
/// model work through its cancellation flag.
export async function stop(): Promise<void> {
  const requestId = activeRequest;
  if (requestId == null || !$sending.get()) return;
  activeRequest = null;
  $sending.set(false);
  resetAnswerState();
  try {
    await invoke(COMMANDS.askCancel, { requestId });
  } catch {
    // A cancel that never lands leaves the ask to settle on its own.
  }
}
