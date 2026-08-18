import { atom } from "nanostores";
import { invoke } from "@tauri-apps/api/core";
import { COMMANDS, EVENTS, initStatusStream } from "../ipc";

export type DetectPhase = "off" | "needs_permission" | "watching";

/** Window frame in logical points, top-left origin — same coordinate space as Tauri positions (no Y flip). x/y = top-left corner. */
export type Frame = {
  x: number;
  y: number;
  width: number;
  height: number;
};

export type DetectStatus = {
  phase: DetectPhase;
  detected: boolean;
  appName: string | null;
  bundleId: string | null;
  kind: "apple_mail" | "outlook" | "mail_client" | "gmail_browser" | null;
  frame: Frame | null;
};

export const $detectStatus = atom<DetectStatus | null>(null);

export function initDetect(): void {
  initStatusStream(EVENTS.detectStatus, COMMANDS.detectStatus, $detectStatus);
}

export function startDetection(): void {
  invoke(COMMANDS.detectStart).catch(console.error);
}

export function openSettings(): void {
  invoke(COMMANDS.openAccessibilitySettings).catch(console.error);
}
