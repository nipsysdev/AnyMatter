import { configDefaults, defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";
import { resolve } from "node:path";
export default defineConfig({
  plugins: [react()],
  // Third copy of the "@" alias by design: vite.config.ts lives in the
  // composite tsconfig.node project, so importing its resolve block
  // here breaks `tsc` (TS6305). The alias must stay spelled out per
  // config.
  resolve: {
    alias: {
      "@": resolve(import.meta.dirname, "src"),
    },
  },
  test: {
    environment: "happy-dom",
    // The eval harness and its GUI run their own suites under
    // anymatter_eval/gui (own config and import aliases). .kilo
    // holds agent worktree copies of the repo that would double
    // every match.
    exclude: [...configDefaults.exclude, "anymatter_eval/**", ".kilo/**"],
    setupFiles: ["./vitest.setup.ts"],
  },
});
