import type { AccountStatus } from "./ipc";

/** The identity shown for a connected source: the mailbox owner's
 * derived email address, falling back to the file label on sources
 * imported before derivation existed. */
export function sourceIdentity(account: AccountStatus): string | null {
  const source = account.source;
  if (source === null) return null;
  return source.address ?? source.label;
}
