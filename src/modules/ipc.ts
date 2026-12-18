import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { WritableAtom } from "nanostores";

export const EVENTS = {
  mlxStatus: "mlx://status",
  ingestStatus: "ingest://status",
  jobsStatus: "jobs://status",
  accountProgress: "account://progress",
} as const;

export const COMMANDS = {
  quit: "quit",
  mlxStatus: "mlx_status",
  ask: "ask",
  askCancel: "ask_cancel",
  askGreeting: "ask_greeting",
  ingestStatus: "ingest_status",
  ingestStart: "ingest_start",
  openFullDiskAccessSettings: "open_full_disk_access_settings",
  jobsStatus: "jobs_status",
  storeStatus: "store_status",
  storeReset: "store_reset",
  accountStatus: "account_status",
  accountChooseAppleMail: "account_choose_apple_mail",
  accountImportMbox: "account_import_mbox",
  accountClear: "account_clear",
  accountCheckAccess: "account_check_access",
  relaunchApp: "relaunch_app",
} as const;

const inited = new Set<string>();

export function initStatusStream<T>(
  event: string,
  command: string,
  atom: WritableAtom<T | null>,
): void {
  if (inited.has(event)) return;
  inited.add(event);

  let gotEvent = false;

  // Subscription lives for the app lifetime — initialized once at startup,
  // so no StrictMode double-mount teardown is needed. Guard is keyed by the
  // event name so independent streams (mlx, ingest) never collide.
  const unlisten: Promise<UnlistenFn> = listen<T>(event, (e) => {
    gotEvent = true;
    atom.set(e.payload);
  });
  unlisten.catch(console.error);

  // Initial one-shot; ignore it if an event has already given us fresher
  // state. A failure here is logged — never silently swallowed — so a dead
  // backend surfaces in the console instead of a stuck-on-loading UI.
  invoke<T>(command)
    .then((s) => {
      if (!gotEvent) atom.set(s);
    })
    .catch((e: unknown) => {
      console.error(`[anymatter] ${command} failed:`, e);
    });
}

export function toError(e: unknown): string {
  if (e instanceof Error) return e.message;
  if (typeof e === "string") return e;
  try {
    return JSON.stringify(e);
  } catch {
    return String(e);
  }
}
