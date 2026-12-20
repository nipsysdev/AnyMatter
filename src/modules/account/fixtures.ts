import type { AccountStatus } from "./ipc";

export function mboxAccount(
  label: string,
  overrides?: Partial<AccountStatus>,
): AccountStatus {
  return {
    source: { kind: "mbox", label },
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
