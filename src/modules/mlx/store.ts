import { atom } from "nanostores";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type Phase = "not_started" | "starting" | "ready" | "failed";

export type MlxStatus = {
  ready: boolean;
  base_url: string | null;
  phase: Phase;
  detail: string;
};

export const $mlxStatus = atom<MlxStatus | null>(null);

let inited = false;

export function initMlx(): void {
  if (inited) return;
  inited = true;

  let gotEvent = false;

  // Subscription lives for the app lifetime — initialized once at startup,
  // so no StrictMode double-mount teardown is needed.
  listen<MlxStatus>("mlx://status", (e) => {
    gotEvent = true;
    $mlxStatus.set(e.payload);
  });

  // Initial one-shot; ignore it if an event has already given us fresher state.
  invoke<MlxStatus>("mlx_status")
    .then((s) => {
      if (!gotEvent) $mlxStatus.set(s);
    })
    .catch(() => {});
}
