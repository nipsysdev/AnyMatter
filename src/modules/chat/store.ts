import { atom } from "nanostores";
import { Channel, invoke } from "@tauri-apps/api/core";
import { COMMANDS, toError } from "../ipc";

export type AskPhase = "searching_mail" | "generating";

export type AskEvent =
  | { event: "status"; data: { phase: AskPhase } }
  | { event: "delta"; data: { text: string } }
  | { event: "done"; data: { text: string } };

export type Greeting = {
  examples: string[];
  privacyLine: string;
};

export const $input = atom("");
export const $reply = atom("");
export const $sending = atom(false);
export const $error = atom<string | null>(null);
export const $phase = atom<AskPhase | null>(null);
export const $greeting = atom<Greeting | null>(null);

export function setInput(v: string): void {
  $input.set(v);
  if ($error.get()) $error.set(null);
}

/// One-shot on mount; a null/failed result keeps the plain empty
/// state. Contact names render in-process and never reach logs.
export async function loadGreeting(): Promise<void> {
  try {
    const greeting = await invoke<Greeting | null>(COMMANDS.askGreeting);
    if (greeting?.examples?.length) $greeting.set(greeting);
  } catch {
    // A dead greeting is cosmetic: the empty state stays.
  }
}

export async function send(): Promise<void> {
  const question = $input.get().trim();
  if (!question || $sending.get()) return;
  setInput("");
  $sending.set(true);
  $error.set(null);
  $reply.set("");
  $phase.set(null);
  const onEvent = new Channel<AskEvent>();
  onEvent.onmessage = (msg) => {
    switch (msg.event) {
      case "status":
        $phase.set(msg.data.phase);
        break;
      case "delta":
        $reply.set($reply.get() + msg.data.text);
        break;
      case "done":
        $reply.set(msg.data.text);
        $phase.set(null);
        break;
    }
  };
  try {
    await invoke<string>(COMMANDS.ask, { question, onEvent });
  } catch (e) {
    $error.set(toError(e));
  } finally {
    $sending.set(false);
    $phase.set(null);
  }
}
