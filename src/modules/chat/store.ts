import { atom } from "nanostores";
import { Channel, invoke } from "@tauri-apps/api/core";

export type ChatEvent =
  | { event: "delta"; data: { text: string } }
  | { event: "done"; data: { text: string } };

export const $input = atom("");
export const $reply = atom("");
export const $sending = atom(false);
export const $error = atom<string | null>(null);

function toError(e: unknown): string {
  if (e instanceof Error) return e.message;
  if (typeof e === "string") return e;
  try {
    return JSON.stringify(e);
  } catch {
    return String(e);
  }
}

export function setInput(v: string): void {
  $input.set(v);
  if ($error.get()) $error.set(null);
}

export async function send(): Promise<void> {
  const p = $input.get().trim();
  if (!p || $sending.get()) return;
  setInput(""); // clear immediately — the message is captured in `p`
  $sending.set(true);
  $error.set(null);
  $reply.set("");
  const onEvent = new Channel<ChatEvent>();
  onEvent.onmessage = (msg) => {
    if (msg.event === "delta") $reply.set($reply.get() + msg.data.text);
    else $reply.set(msg.data.text);
  };
  try {
    await invoke<string>("mlx_chat", { prompt: p, onEvent });
  } catch (e) {
    $error.set(toError(e));
  } finally {
    $sending.set(false);
  }
}
