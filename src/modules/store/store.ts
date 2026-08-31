import { atom } from "nanostores";
import { invoke } from "@tauri-apps/api/core";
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

// The store has no change event (unlike mlx/detect/ingest/jobs): this is
// a one-shot pull at popover startup, following initStatusStream's
// one-shot-invoke pattern — errors are logged, never thrown.
export function initStore(): void {
  if (inited) return;
  inited = true;
  invoke<StoreStatus>(COMMANDS.storeStatus)
    .then((s) => $storeStatus.set(s))
    .catch((e) => console.error(`[anymatter] ${COMMANDS.storeStatus} failed:`, e));
}
