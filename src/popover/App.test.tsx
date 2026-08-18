import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import App from "./App";
import { $mlxStatus } from "../modules/mlx/store";
import { readyStatus } from "../modules/mlx/fixtures";
import { $detectStatus } from "../modules/detect/store";
import { EXPECTED_LABEL, watchingDetect } from "../modules/detect/fixtures";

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
    expect(screen.getByText(EXPECTED_LABEL)).toBeDefined();
    expect(screen.getByText("Ask me anything.")).toBeDefined();
    expect(screen.getByRole("textbox")).toBeDefined();
  });
});
