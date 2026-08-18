import { mockIPC } from "@tauri-apps/api/mocks";

// mockIPC wrapper that records every non-event command that reaches the mock.
// shouldMockEvents is always on so `listen`/`emit`/unlisten work.
export function mockCommands(
  handler: (cmd: string, payload?: unknown) => unknown,
): string[] {
  const calls: string[] = [];
  mockIPC(
    (cmd, payload) => {
      calls.push(cmd);
      return handler(cmd, payload);
    },
    { shouldMockEvents: true },
  );
  return calls;
}
