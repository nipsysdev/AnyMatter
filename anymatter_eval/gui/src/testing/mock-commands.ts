import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";

// mockIPC wrapper that records every non-event command that reaches the mock.
// shouldMockEvents is always on so `listen`/`emit`/unlisten work, and the
// main window's presence is mocked so getCurrentWindow() resolves in tests.
export function mockCommands(
  handler: (cmd: string, payload?: unknown) => unknown,
): string[] {
  const calls: string[] = [];
  mockWindows("main");
  mockIPC(
    (cmd, payload) => {
      calls.push(cmd);
      return handler(cmd, payload);
    },
    { shouldMockEvents: true },
  );
  return calls;
}
