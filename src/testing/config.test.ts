/// <reference types="node" />
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";

// Guards the silent-IPC-death class: a window added to tauri.conf.json
// without a matching capability entry gets a dead webview IPC, and a
// missing url file gets a blank window. Vitest runs from the repo root.

const root = process.cwd();

type WindowConfig = { label: string; url: string };

const conf = JSON.parse(
  readFileSync(join(root, "src-tauri/tauri.conf.json"), "utf8"),
) as { app: { windows: WindowConfig[] } };

const capabilityWindowLists: string[][] = readdirSync(
  join(root, "src-tauri/capabilities"),
)
  .filter((name) => name.endsWith(".json"))
  .map((name) => {
    const capability = JSON.parse(
      readFileSync(join(root, "src-tauri/capabilities", name), "utf8"),
    ) as { windows?: string[] };
    return capability.windows ?? [];
  });

describe("window config cohesion", () => {
  it("every configured window appears in some capability's windows list", () => {
    for (const win of conf.app.windows) {
      const covered = capabilityWindowLists.some((list) =>
        list.includes(win.label),
      );
      expect(covered, `window "${win.label}" is in no capability`).toBe(true);
    }
  });

  it("every window url resolves to a file at the repo root", () => {
    for (const win of conf.app.windows) {
      expect(
        existsSync(join(root, win.url)),
        `window "${win.label}" url "${win.url}" not found`,
      ).toBe(true);
    }
  });
});
