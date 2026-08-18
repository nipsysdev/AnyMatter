import { atom } from "nanostores";
import { COMMANDS, EVENTS, initStatusStream } from "../ipc";

export type Phase = "not_started" | "starting" | "ready" | "failed";

export type MlxStatus = {
  ready: boolean;
  baseUrl: string | null;
  phase: Phase;
  detail: string;
};

export const $mlxStatus = atom<MlxStatus | null>(null);

export function initMlx(): void {
  initStatusStream(EVENTS.mlxStatus, COMMANDS.mlxStatus, $mlxStatus);
}
