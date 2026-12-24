import { formatCount } from "@/lib/format";
import type { AccountErrorCode } from "./ipc";

export const GENERIC_ERROR_TITLE = "Something went wrong.";

export const ARCHIVE_UNREADABLE_DETAIL =
  "The local archive could not be read.";

export const UNKNOWN_ERROR_DETAIL =
  "An unexpected problem came up. Try again.";

// The wipe takes the whole store, so the swap and start-over
// confirmations carry the same warning.
export const WIPE_ALL_WARNING =
  "Everything AnyMatter holds goes — the mail, the index, and every " +
  "note, fact, and filing made on it. This cannot be undone.";

const WINDOW_ACTION_UNAVAILABLE =
  "This action isn't available from this window.";

export const ERROR_COPY: Record<AccountErrorCode, string> = {
  source_exists: "Another source is already active.",
  store_unavailable: "The local archive isn't available. Try again.",
  source_store: "The local archive isn't available. Try again.",
  store_reset_failed:
    "The wipe didn't complete. Nothing was changed. Try again.",
  import_failed: "The import didn't complete. Try again.",
  import_not_mbox: "That isn't a mailbox file or an Apple Mail export.",
  import_read: "That file could not be read.",
  import_too_large: "That file is too large to import.",
  import_leading_garbage: "That file does not look like an .mbox export.",
  import_no_messages: "That file contains no messages.",
  import_superseded: "The source changed during the import. Try again.",
  import_store_inactive: "The local archive isn't available. Try again.",
  import_store: "Saving the import failed. Try again.",
  rollback_failed:
    "The import failed and its cleanup did not complete. Start over to wipe it.",
  clear_not_allowed: WINDOW_ACTION_UNAVAILABLE,
};

export function progressLine(done: number, total: number): string {
  return `${formatCount(done)} of ${formatCount(total)} messages`;
}
