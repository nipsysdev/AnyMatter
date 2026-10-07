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
  // `now` is state seeded at mount: render stays pure, and the expiry
  // timer refreshes it when the window lapses.
  const [now, refreshNow] = useState(() => Date.now());
  const wipeUnixMs = status?.lastDerivationWipeUnixMs ?? null;

  // Level-triggered like JobsRow's dwell: the notice drops the moment
  // the window expires, even while the window stays open. Visibility is
  // closed at the boundary (<= window), so the re-evaluation is
  // scheduled at expiry + 1ms — the first instant the notice can read
  // stale — never at the boundary itself.
  useEffect(() => {
    if (wipeUnixMs === null || !noticeVisible(wipeUnixMs, now)) return;
    const expiry = wipeUnixMs + NOTICE_WINDOW_MS;
    const timer = setTimeout(
      () => {
        refreshNow(Date.now());
      },
      Math.max(expiry + 1 - Date.now(), 0),
    );
    return () => {
      clearTimeout(timer);
    };
  }, [wipeUnixMs, now]);

  if (wipeUnixMs === null || !noticeVisible(wipeUnixMs, now)) return null;

  return (
    <div className="notice" role="status">
      <span className="notice-label">{NOTICE_TEXT}</span>
    </div>
  );
}

export default NoticeRow;
