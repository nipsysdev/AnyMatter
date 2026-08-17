import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import App from "./App";
import { $mlxStatus, type MlxStatus } from "./modules/mlx/store";
import { $detectStatus, type DetectStatus } from "./modules/detect/store";

const readyStatus: MlxStatus = {
  ready: true,
  base_url: "http://127.0.0.1:8787",
  phase: "ready",
  detail: "",
};

function watchingDetect(): DetectStatus {
  return {
    phase: "watching",
    detected: true,
    appName: "Mail",
    bundleId: "com.apple.mail",
    kind: "apple_mail",
    frame: { x: 395.4, y: 105.6, width: 1280.2, height: 720.9 },
  };
}

beforeEach(() => {
  $mlxStatus.set(null);
  $detectStatus.set(null);
});

afterEach(() => {
  cleanup();
  clearMocks();
});

describe("App composition", () => {
  it("renders header, detect row, and chat panel from the shared atoms", () => {
    $mlxStatus.set(readyStatus);
    $detectStatus.set(watchingDetect());
    render(<App />);

    expect(screen.getByText("AnyMatter")).toBeDefined();
    expect(screen.getByRole("button", { name: "Quit" })).toBeDefined();
    expect(screen.getByText("Mail · 395,106 1280×721")).toBeDefined();
    expect(screen.getByText("Ask me anything.")).toBeDefined();
    expect(screen.getByRole("textbox")).toBeDefined();
  });
});
