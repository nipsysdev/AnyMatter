import { formatCount } from "@/lib/format";
import type { FailedIngestPhase, ProgressFailureCause } from "./closeCondition";
import type { AccountErrorCode, SourceKind } from "./ipc";

export const GENERIC_ERROR_TITLE = "Something went wrong.";

export const ARCHIVE_UNREADABLE_DETAIL =
  "The local archive could not be read.";

export const MAIL_ABSENT_TITLE =
  "Apple Mail isn't set up on this Mac. Set it up first, or import a .mbox file instead.";

export const APPLE_MIRROR_ERROR_TITLE = "Syncing your mail failed. Try again.";

export const APPLE_INGEST_ERROR_TITLES: Record<FailedIngestPhase, string> = {
  error: "Reading your mail failed. Try again.",
  needs_permission:
    "AnyMatter lost Full Disk Access. Grant it again in System Settings.",
  unavailable: "Apple Mail isn't available right now. Try again.",
};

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
  action_not_allowed: WINDOW_ACTION_UNAVAILABLE,
};

export function progressFailureTitle(cause: ProgressFailureCause): string {
  if (cause.kind === "mirror_sync_failed") return APPLE_MIRROR_ERROR_TITLE;
  return APPLE_INGEST_ERROR_TITLES[cause.phase];
}

export function progressLine(
  source: SourceKind,
  done: number,
  total: number,
  ingestMessageCount: number | null,
): string {
  if (source === "mbox") {
    return `${formatCount(done)} of ${formatCount(total)} messages`;
  }
  if (ingestMessageCount === null) {
    return "Counting your mail...";
  }
  return `${formatCount(ingestMessageCount)} messages`;
}

export function sourceName(source: SourceKind | null): string {
  if (source === "apple") return "Apple Mail";
  if (source === "mbox") return "a .mbox file";
  return "your chosen source";
}
