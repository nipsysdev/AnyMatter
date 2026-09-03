import "./SearchView.css";
import { useState, type FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { COMMANDS, toError } from "../ipc";

// The store_search hit fields SearchView consumes — a subset of the
// backend's wire hit. Ids arrive as STRINGS (message ids are 63-bit
// and would lose precision as JS numbers).
export type SearchHit = {
  messageId: string;
  mailRowid: string;
  subject: string | null;
  sender: string | null;
  dateReceived: number | null;
  snippet: string;
};

const hitDate = new Intl.DateTimeFormat(undefined, { dateStyle: "medium" });

export function hitMeta(hit: SearchHit): string {
  const date =
    typeof hit.dateReceived === "number"
      ? hitDate.format(new Date(hit.dateReceived * 1000))
      : "";
  return [hit.sender ?? "", date].filter(Boolean).join(" · ");
}

function SearchView() {
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<SearchHit[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [searching, setSearching] = useState(false);

  function onSearch(e: FormEvent) {
    e.preventDefault();
    const q = query.trim();
    if (!q || searching) return;
    setSearching(true);
    setError(null);
    invoke<SearchHit[]>(COMMANDS.storeSearch, { query: q })
      .then((results) => setHits(results))
      .catch((err) => {
        setHits(null);
        setError(toError(err));
      })
      .finally(() => setSearching(false));
  }

  return (
    <div className="view search-view">
      <form className="search-form" onSubmit={onSearch}>
        <input
          value={query}
          onChange={(e) => setQuery(e.currentTarget.value)}
          placeholder="Search your mail…"
          aria-label="Search mail"
        />
        <button className="search-go" type="submit" disabled={searching || !query.trim()}>
          Search
        </button>
      </form>
      {error && <div className="search-status err">{error}</div>}
      {!error && hits !== null && hits.length === 0 && (
        <div className="search-status">No matches.</div>
      )}
      {hits && hits.length > 0 && (
        <ul className="search-results">
          {hits.map((hit) => (
            <li key={hit.messageId} className="search-hit">
              <span className="search-subject">{hit.subject ?? "(no subject)"}</span>
              {hit.snippet && <span className="search-snippet">{hit.snippet}</span>}
              {hitMeta(hit) && <span className="search-meta">{hitMeta(hit)}</span>}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export default SearchView;
