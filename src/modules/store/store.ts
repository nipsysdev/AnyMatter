import { atom } from "nanostores";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { COMMANDS } from "../ipc";

export type DerivationWipeScope = "full" | "bodies";

export type StoreStatus = {
  active: boolean;
  schemaVersion: number;
  messages: number;
  classifications: number;
  lastOpenUnixMs: number;
  lastError: string | null;
  lastSyncError: string | null;
  lastDerivationWipeUnixMs: number | null;
  lastDerivationWipeScope: DerivationWipeScope | null;
};

export const $storeStatus = atom<StoreStatus | null>(null);

let inited = false;
let pullInFlight = false;

function pullStoreStatus(): void {
  if (pullInFlight) return;
  pullInFlight = true;
  invoke<StoreStatus>(COMMANDS.storeStatus)
    .then((s) => {
      $storeStatus.set(s);
    })
    .catch((e: unknown) => {
      console.error(`[anymatter] ${COMMANDS.storeStatus} failed:`, e);
    })
    .finally(() => {
      pullInFlight = false;
    });
}

// The store has no change event (unlike mlx/ingest/jobs), so status
// is pulled, never pushed: once at startup, and again on each window
// focus — the main window's webview lives for the whole app session, so
// focus is the only signal that it was shown again. A pull while another
// is still in flight is skipped; errors are logged, never thrown.
export function initStore(): void {
  if (inited) return;
  inited = true;
  pullStoreStatus();
  getCurrentWindow()
    .onFocusChanged(({ payload: focused }) => {
      if (focused) pullStoreStatus();
    })
    .catch((e: unknown) => {
      console.error("[anymatter] store focus listener failed:", e);
    });
}
