import type { StoreStatus } from "./store";

export function storeStatus(overrides?: Partial<StoreStatus>): StoreStatus {
  return {
    active: true,
    schemaVersion: 4,
    messages: 11732,
    classifications: 0,
    lastOpenUnixMs: 1787875200000,
    lastError: null,
    lastSyncError: null,
    lastDerivationWipeUnixMs: null,
    lastDerivationWipeScope: null,
    ...overrides,
  };
}
