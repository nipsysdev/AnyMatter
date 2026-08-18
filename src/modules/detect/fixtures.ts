import type { DetectStatus, Frame } from "./store";

export const frame: Frame = {
  x: 395.4,
  y: 105.6,
  width: 1280.2,
  height: 720.9,
};

export const EXPECTED_LABEL = "Mail · 395,106 1280×721";

export function watchingDetect(
  overrides?: Partial<DetectStatus>,
): DetectStatus {
  return {
    phase: "watching",
    detected: true,
    appName: "Mail",
    bundleId: "com.apple.mail",
    kind: "apple_mail",
    frame,
    ...overrides,
  };
}

export function offDetect(): DetectStatus {
  return {
    phase: "off",
    detected: false,
    appName: null,
    bundleId: null,
    kind: null,
    frame: null,
  };
}

export function needsPermissionDetect(): DetectStatus {
  return {
    phase: "needs_permission",
    detected: false,
    appName: null,
    bundleId: null,
    kind: null,
    frame: null,
  };
}
