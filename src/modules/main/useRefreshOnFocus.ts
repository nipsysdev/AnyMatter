import { useEffect, useRef } from "react";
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
// be handled. Refresh returns its pull promise so pulls run one at a
// time; focus events arriving mid-pull collapse into one pending flag
// that triggers exactly one follow-up pull when the active one settles.
// The flight guard lives in refs, not effect closures: StrictMode runs
// effects twice on one fiber in dev, and only ref state survives that,
// so the second run coalesces into the first pull instead of issuing a
// duplicate backend call.
export function useRefreshOnFocus(refresh: () => void | Promise<void>): void {
  const inFlight = useRef(false);
  const pending = useRef(false);
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    let disposed = false;

    const pull = () => {
      inFlight.current = true;
      Promise.resolve(refresh())
        .catch((e) => console.error("[anymatter] refresh failed:", e))
        .finally(() => {
          inFlight.current = false;
          if (pending.current && !disposed) {
            pending.current = false;
            pull();
          }
        });
    };

    const requestPull = () => {
      if (inFlight.current) {
        pending.current = true;
        return;
      }
      pull();
    };

    requestPull();
    listen(TauriEvent.WINDOW_FOCUS, requestPull, {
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
