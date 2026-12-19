import { atom } from "nanostores";
import { invoke } from "@tauri-apps/api/core";
import { COMMANDS, EVENTS, initStatusStream } from "../ipc";

export type IngestPhase =
  | "off"
  | "needs_permission"
  | "reading"
  | "unavailable"
  | "error";

export type IngestStatus = {
  started: boolean;
  phase: IngestPhase;
  detail: string;
  messageCount: number;
  mailboxCount: number;
  conversationCount: number;
  addressCount: number;
  lastSyncUnixMs: number;
};

export const $ingestStatus = atom<IngestStatus | null>(null);

export function initIngest(): void {
  initStatusStream(EVENTS.ingestStatus, COMMANDS.ingestStatus, $ingestStatus);
}

export function resetIngestStatus(): void {
  $ingestStatus.set(null);
}

export function startIngestion(): void {
  invoke(COMMANDS.ingestStart).catch(console.error);
}

export function openFullDiskAccessSettings(): void {
  invoke(COMMANDS.openFullDiskAccessSettings).catch(console.error);
}
