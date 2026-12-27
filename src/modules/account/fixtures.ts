import type { AccountSource, AccountStatus } from "./ipc";

export function mboxAccount(
  label: string,
  overrides?: Partial<AccountStatus>,
): AccountStatus {
  return {
    source: { kind: "mbox", label, address: null },
    messageCount: 12400,
    ...overrides,
  };
}

export function noSourceAccount(
  overrides?: Partial<AccountStatus>,
): AccountStatus {
  return {
    source: null,
    messageCount: 0,
    ...overrides,
  };
}

export function mboxSource(
  label: string,
  address: string | null = null,
): AccountSource {
  return { kind: "mbox", label, address };
}
