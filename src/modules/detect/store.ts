import { atom } from "nanostores";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type DetectPhase = "off" | "needs_permission" | "watching";

export type DetectFrame = {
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
  kind: "apple_mail" | "outlook" | "gmail_browser" | null;
  frame: DetectFrame | null;
};

export const $detectStatus = atom<DetectStatus | null>(null);

let inited = false;

export function initDetect(): void {
  if (inited) return;
  inited = true;

  let gotEvent = false;

  // Same lifetime-once pattern as initMlx.
  listen<DetectStatus>("detect://status", (e) => {
    gotEvent = true;
    $detectStatus.set(e.payload);
  });

  // Initial one-shot; ignore it if an event has already given us fresher state.
  invoke<DetectStatus>("detect_status")
    .then((s) => {
      if (!gotEvent) $detectStatus.set(s);
    })
    .catch(() => {});
}

export function startDetection(): void {
  invoke("detect_start").catch(console.error);
}

export function openSettings(): void {
  invoke("open_accessibility_settings").catch(console.error);
}
