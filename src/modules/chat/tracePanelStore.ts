import { atom } from "nanostores";

export const $tracePanelOpen = atom(false);
export const $shownTraceRequestId = atom<number | null>(null);
export function openTrace(requestId: number): void { $shownTraceRequestId.set(requestId); $tracePanelOpen.set(true); }
export function closeTrace(): void { $shownTraceRequestId.set(null); $tracePanelOpen.set(false); }
