import "./NoticeRow.css";
import { useStore } from "@nanostores/react";
import { useEffect, useState } from "react";
import { $storeStatus } from "./store";

export const NOTICE_WINDOW_MS = 15 * 60 * 1000;

export const NOTICE_TEXT = "AnyMatter update: re-processing your mail";

export function noticeVisible(
  wipeUnixMs: number | null | undefined,
  now: number,
): boolean {
  return typeof wipeUnixMs === "number" && now - wipeUnixMs <= NOTICE_WINDOW_MS;
}

function NoticeRow() {
  const status = useStore($storeStatus);
  const [tick, reevaluate] = useState(0);
  const now = Date.now();
  const wipeUnixMs = status?.lastDerivationWipeUnixMs ?? null;

  // Level-triggered like JobsRow's dwell: the notice drops the moment
  // the window expires, even while the popover stays open.
  useEffect(() => {
    if (wipeUnixMs === null || !noticeVisible(wipeUnixMs, now)) return;
    const expiry = wipeUnixMs + NOTICE_WINDOW_MS;
    const timer = setTimeout(
      () => reevaluate((n) => n + 1),
      Math.max(expiry - Date.now(), 0),
    );
    return () => clearTimeout(timer);
  }, [wipeUnixMs, tick]);

  if (wipeUnixMs === null || !noticeVisible(wipeUnixMs, now)) return null;

  return (
    <div className="notice" role="status">
      <span className="notice-label">{NOTICE_TEXT}</span>
    </div>
  );
}

export default NoticeRow;
