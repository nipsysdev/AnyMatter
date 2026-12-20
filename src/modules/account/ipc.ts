import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { COMMANDS, EVENTS } from "../ipc";

export type SourceKind = "apple" | "mbox";

export type AccountSource = {
  kind: SourceKind;
  label: string;
  /** The mailbox owner's derived email address; null keeps the label
   * as the source's identity. */
  address: string | null;
};

export type AccountStatus = {
  source: AccountSource | null;
  messageCount: number;
};

/** Any account://progress payload, keyed by its phase tag; only the
 * importing phase carries counters. */
export type AccountProgressEvent = {
  phase: string;
  done?: number;
  total?: number;
};

export function onAccountProgress(
  handler: (progress: AccountProgressEvent) => void,
): Promise<UnlistenFn> {
  return listen<AccountProgressEvent>(EVENTS.accountProgress, (event) => {
    handler(event.payload);
  });
}

/** Stable rejection codes the backend answers with; the dialog keys
 * its branching (wipe before re-choose, error copy) on these. */
export const ACCOUNT_ERROR_CODES = [
  "source_exists",
  "store_unavailable",
  "source_store",
  "store_reset_failed",
  "import_failed",
  "import_not_mbox",
  "import_read",
  "import_too_large",
  "import_leading_garbage",
  "import_no_messages",
  "import_superseded",
  "import_store_inactive",
  "import_store",
  "rollback_failed",
  "clear_not_allowed",
] as const;

export type AccountErrorCode = (typeof ACCOUNT_ERROR_CODES)[number];

export function accountErrorCode(e: unknown): AccountErrorCode | null {
  let message = "";
  if (typeof e === "string") {
    message = e;
  } else if (e instanceof Error) {
    message = e.message;
  }
  const known = (ACCOUNT_ERROR_CODES as readonly string[]).includes(message);
  return known ? (message as AccountErrorCode) : null;
}

export function fetchAccountStatus(): Promise<AccountStatus> {
  return invoke<AccountStatus>(COMMANDS.accountStatus);
}

export function importMbox(path: string): Promise<AccountStatus> {
  return invoke<AccountStatus>(COMMANDS.accountImportMbox, { path });
}

export function clearAccount(): Promise<AccountStatus> {
  return invoke<AccountStatus>(COMMANDS.accountClear);
}
