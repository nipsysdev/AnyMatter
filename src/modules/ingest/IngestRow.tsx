import "./IngestRow.css";
import { useStore } from "@nanostores/react";
import {
  $ingestStatus,
  openFullDiskAccessSettings,
  startIngestion,
} from "./store";

// detail is backend-controlled static text (schema/path reasons) — render as
// plain text only, never as markup.
function withDetail(label: string, detail: string): string {
  return detail ? `${label} · ${detail}` : label;
}

function IngestRow() {
  const ingest = useStore($ingestStatus);

  if (ingest === null) return null;

  if (ingest.phase === "needs_permission") {
    return (
      <div className="ingest">
        <span className="ingest-label">Needs Full Disk Access</span>
        <button className="ingest-open" onClick={openFullDiskAccessSettings}>
          Open Settings
        </button>
      </div>
    );
  }

  if (ingest.phase === "reading") {
    return (
      <div className="ingest">
        <span
          className="dot"
          data-state="ready"
          role="status"
          aria-label="Reading Apple Mail"
        />
        <span className="ingest-label">{`${String(ingest.messageCount)} messages · ${String(ingest.mailboxCount)} mailboxes · ${String(ingest.conversationCount)} conversations`}</span>
      </div>
    );
  }

  if (ingest.phase === "unavailable") {
    return (
      <div className="ingest">
        <span className="ingest-label">
          {withDetail("Mail data unavailable", ingest.detail)}
        </span>
      </div>
    );
  }

  if (ingest.phase === "error") {
    return (
      <div className="ingest">
        <span className="ingest-label">
          {withDetail("Reading failed", ingest.detail)}
        </span>
        <button className="ingest-retry" onClick={startIngestion}>
          Retry
        </button>
      </div>
    );
  }

  return (
    <div className="ingest">
      <span className="ingest-label">Local mail reading off</span>
      <button className="ingest-start" onClick={startIngestion}>
        Read Apple Mail
      </button>
    </div>
  );
}

export default IngestRow;
