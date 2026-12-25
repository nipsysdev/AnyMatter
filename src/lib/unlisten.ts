// Teardown for Tauri event subscriptions: the unlisten function arrives
// through a promise, and its rejection must not surface unhandled when
// an unmount races the subscription resolving.
export function unlistenSafely(
  subscription: Promise<() => void>,
  label: string,
): void {
  void subscription
    .then((unlisten) => {
      unlisten();
    })
    .catch((cause: unknown) => {
      console.error(`[anymatter] ${label} unlisten failed:`, cause);
    });
}
