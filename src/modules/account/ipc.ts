import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { IngestPhase } from "../ingest/store";
import { COMMANDS, EVENTS } from "../ipc";

export type SourceKind = "apple" | "mbox";

export type AccountSource = {
  kind: SourceKind;
  label: string;
};

export type JobPhase =
  | "idle"
  | "running"
  | "fetching_model"
  | "done"
  | "error";

export type JobProgress = {
  id: "mirror_sync" | "body_backfill" | "extraction_backfill" | "embedding_backfill";
  phase: JobPhase;
  processed: number;
  total: number;
  updatedAtUnixMs: number;
  message?: string;
};

export type AccessResult = "granted" | "denied" | "mail_absent";

export type AccountStatus = {
  source: AccountSource | null;
  messageCount: number;
  access: AccessResult;
  mirrorPhase: IngestPhase;
  extraction: JobProgress | null;
  embedding: JobProgress | null;
};

export type AccountProgress =
  | { phase: "importing"; done: number; total: number }
  | {
      phase: "import_done";
      messages: number;
      conversations: number;
      bodiesReady: number;
      bodiesUnavailable: number;
    }
  | { phase: "error"; message: string; code: string };

/** Stable rejection codes the backend answers with; the dialog keys
 * its branching (wipe before re-choose, error copy) on these. */
export const ACCOUNT_ERROR_CODES = [
  "source_exists",
  "import_read",
  "import_too_large",
  "import_leading_garbage",
  "import_no_messages",
  "import_store_inactive",
  "import_store",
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

export function onAccountProgress(
  handler: (progress: AccountProgress) => void,
): Promise<UnlistenFn> {
  return listen<AccountProgress>(EVENTS.accountProgress, (event) => {
    handler(event.payload);
  });
}

export function fetchAccountStatus(): Promise<AccountStatus> {
  return invoke<AccountStatus>(COMMANDS.accountStatus);
}

export function chooseAppleMail(): Promise<AccountStatus> {
  return invoke<AccountStatus>(COMMANDS.accountChooseAppleMail);
}

export function importMbox(path: string): Promise<AccountStatus> {
  return invoke<AccountStatus>(COMMANDS.accountImportMbox, { path });
}

export function clearAccount(): Promise<AccountStatus> {
  return invoke<AccountStatus>(COMMANDS.accountClear);
}

export function checkAccess(): Promise<{ access: AccessResult }> {
  return invoke<{ access: AccessResult }>(COMMANDS.accountCheckAccess);
}

export function relaunchApp(): Promise<void> {
  return invoke(COMMANDS.relaunchApp).then(() => undefined);
}
