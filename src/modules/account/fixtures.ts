import type { AccountStatus } from "./ipc";

export function appleAccount(overrides?: Partial<AccountStatus>): AccountStatus {
  return {
    source: { kind: "apple", label: "Apple Mail" },
    messageCount: 12400,
    access: "granted",
    mirrorPhase: "reading",
    ...overrides,
  };
}

export function mboxAccount(
  label: string,
  overrides?: Partial<AccountStatus>,
): AccountStatus {
  return { ...appleAccount(), source: { kind: "mbox", label }, ...overrides };
}

export function noSourceAccount(
  overrides?: Partial<AccountStatus>,
): AccountStatus {
  return {
    source: null,
    messageCount: 0,
    access: "granted",
    mirrorPhase: "off",
    ...overrides,
  };
}
