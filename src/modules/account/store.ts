import { atom } from "nanostores";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  fetchAccountStatus,
  onAccountProgress,
  type AccountStatus,
} from "./ipc";

export type AccountDialogMode = "first-run" | "switcher";

export type AccountDialog = { mode: AccountDialogMode } | null;

export const $accountStatus = atom<AccountStatus | null>(null);

// Fail-closed invariant: once the retry ladder is exhausted the app has
// no source and no dialog, so this flag makes MainPanel open the
// first-run dialog on its error step instead of leaving a silent
// interactive shell.
export const $accountStatusFailed = atom(false);

export const $accountDialog = atom<AccountDialog>(null);

// True while an import command is writing: the account://progress
// stream drives it, and any account-status refresh closes it — the
// importing command answers the finished source row.
export const $importing = atom(false);

$accountStatus.subscribe(() => {
  $importing.set(false);
});

export const STATUS_RETRY_DELAYS_MS = [250, 1000, 4000] as const;

let inited = false;
let pullInFlight = false;

function pullWithRetries(
  onStatus: (status: AccountStatus) => void,
  onExhausted: (error: unknown) => void,
): void {
  const attempt = (retryIndex: number) => {
    fetchAccountStatus().then(
      (status) => {
        onStatus(status);
      },
      (error: unknown) => {
        const delay = STATUS_RETRY_DELAYS_MS[retryIndex];
        if (delay === undefined) {
          onExhausted(error);
          return;
        }
        setTimeout(() => {
          attempt(retryIndex + 1);
        }, delay);
      },
    );
  };
  attempt(0);
}

function pullAccountStatus(): void {
  if (pullInFlight) return;
  pullInFlight = true;
  pullWithRetries(
    (status) => {
      pullInFlight = false;
      $accountStatus.set(status);
      $accountStatusFailed.set(false);
    },
    (error) => {
      pullInFlight = false;
      console.error("[anymatter] account_status failed:", error);
      $accountStatusFailed.set(true);
    },
  );
}

// Try again from the dialog's error step: the same ladder as the
// startup pull, resolved to the caller so the flow owns the
// transition into the normal first-run path.
export function retryAccountStatus(): Promise<AccountStatus> {
  $accountStatusFailed.set(false);
  return new Promise<AccountStatus>((resolve, reject) => {
    pullWithRetries(
      (status) => {
        $accountStatus.set(status);
        resolve(status);
      },
      (error) => {
        console.error("[anymatter] account_status failed:", error);
        $accountStatusFailed.set(true);
        reject(
          error instanceof Error ? error : new Error(String(error)),
        );
      },
    );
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
  onAccountProgress((progress) => {
    if (progress.phase === "importing") {
      $importing.set(true);
    }
  }).catch((cause: unknown) => {
    console.error("[anymatter] account progress listener failed:", cause);
  });
  getCurrentWindow()
    .onFocusChanged(({ payload: focused }) => {
      if (focused) pullAccountStatus();
    })
    .catch((cause: unknown) => {
      console.error("[anymatter] account focus listener failed:", cause);
    });
}

export function openAccountDialog(mode: AccountDialogMode): void {
  $accountDialog.set({ mode });
}

export function closeAccountDialog(): void {
  $accountDialog.set(null);
}
