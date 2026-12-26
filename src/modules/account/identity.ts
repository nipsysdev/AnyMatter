import type { AccountStatus } from "./ipc";

/** The mailbox owner's derived address, falling back to the file label. */
export function sourceIdentity(account: AccountStatus): string | null {
  const source = account.source;
  if (source === null) return null;
  return source.address ?? source.label;
}
