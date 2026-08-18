import { computed } from "nanostores";
import type { DetectStatus } from "../detect/store";
import { $detectStatus } from "../detect/store";

export type OverlaySummary = {
  badge: string;
  detail: string | null;
  frameText: string | null;
};

export function summarize(s: DetectStatus | null): OverlaySummary {
  if (s === null) {
    return { badge: "waiting", detail: null, frameText: null };
  }
  if (s.phase === "off") {
    return {
      badge: "off",
      detail: "Enable detection in the popover",
      frameText: null,
    };
  }
  if (s.phase === "needs_permission") {
    return {
      badge: "permission",
      detail: "Grant Accessibility in System Settings",
      frameText: null,
    };
  }
  if (!s.detected) {
    return {
      badge: "watching",
      detail: "No mail client frontmost",
      frameText: null,
    };
  }
  return {
    badge: s.appName ?? "mail client",
    detail: s.kind ? s.kind.split("_").join(" ") : null,
    frameText: s.frame
      ? `${Math.round(s.frame.x)},${Math.round(s.frame.y)} ${Math.round(s.frame.width)}×${Math.round(s.frame.height)}`
      : null,
  };
}

export const $overlaySummary = computed($detectStatus, summarize);
