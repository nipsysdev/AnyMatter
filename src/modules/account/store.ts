import { atom } from "nanostores";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { fetchAccountStatus, type AccountStatus } from "./ipc";

export type AccountDialogMode = "first-run" | "switcher";

export type AccountDialog = { mode: AccountDialogMode } | null;

export const $accountStatus = atom<AccountStatus | null>(null);

export const $accountDialog = atom<AccountDialog>(null);

let inited = false;
let pullInFlight = false;

function pullAccountStatus(): void {
  if (pullInFlight) return;
  pullInFlight = true;
  fetchAccountStatus()
    .then((status) => {
      $accountStatus.set(status);
    })
    .catch((e: unknown) => {
      console.error("[anymatter] account_status failed:", e);
    })
    .finally(() => {
      pullInFlight = false;
    });
}

// No push event exists for the account registry: pulled once at
// startup and again on window focus, so a wipe from the Settings
// window brings the blocking dialog back when the main window is
// shown again.
export function initAccount(): void {
  if (inited) return;
  inited = true;
  pullAccountStatus();
  getCurrentWindow()
    .onFocusChanged(({ payload: focused }) => {
      if (focused) pullAccountStatus();
    })
    .catch((e: unknown) => {
      console.error("[anymatter] account focus listener failed:", e);
    });
}

export function openAccountDialog(mode: AccountDialogMode): void {
  $accountDialog.set({ mode });
}

export function closeAccountDialog(): void {
  $accountDialog.set(null);
}
