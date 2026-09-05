import { useEffect } from "react";
import { listen, TauriEvent, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

// The event-module unlisten fn returns a promise; a failed teardown is
// logged rather than escaping as an unhandled rejection.
function callUnlisten(fn: UnlistenFn): void {
  void Promise.resolve(fn()).catch((e) =>
    console.error("[anymatter] focus unlisten failed:", e),
  );
}

// Pulls fresh data once on mount and again whenever this window regains
// focus, unsubscribing on unmount — including a subscription that is
// still resolving by then. Subscribing via the window-scoped event
// listen keeps the unlisten promise in our hands; Window#onFocusChanged
// discards its inner unlisten promises, so its teardown errors cannot
// be handled.
export function useRefreshOnFocus(refresh: () => void): void {
  useEffect(() => {
    refresh();
    let unlisten: UnlistenFn | null = null;
    let disposed = false;
    listen(TauriEvent.WINDOW_FOCUS, () => refresh(), {
      target: { kind: "Window", label: getCurrentWindow().label },
    })
      .then((fn) => {
        if (disposed) callUnlisten(fn);
        else unlisten = fn;
      })
      .catch((e) =>
        console.error("[anymatter] focus listener failed:", e),
      );
    return () => {
      disposed = true;
      if (unlisten) callUnlisten(unlisten);
    };
  }, [refresh]);
}
