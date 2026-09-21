import "./AnswerFormView.css";
import type { AnswerForm, AnswerLang, CountBreakdown, FormRow } from "./store";

const DATE_OPTIONS: Intl.DateTimeFormatOptions = {
  day: "numeric",
  month: "short",
  year: "numeric",
};

function locale(lang: AnswerLang): string {
  return lang === "fr" ? "fr-FR" : "en-US";
}

function rowDate(row: FormRow, lang: AnswerLang): string | null {
  if (row.dateUnixS == null) return null;
  return new Intl.DateTimeFormat(locale(lang), DATE_OPTIONS).format(
    new Date(row.dateUnixS * 1000),
  );
}

function plural(n: number, one: string, many: string): string {
  return n === 1 ? one : many;
}

// The count line is built from the typed fields only, mirroring the
// Rust sentence's scope parts and its always-on unread clause so the
// two surfaces cannot drift; the backend's bridge sentence stays in
// Rust.
function countLine(counts: CountBreakdown, lang: AnswerLang): string {
  const fr = lang === "fr";
  const parts: string[] = [];
  if (counts.sender) parts.push(fr ? `De ${counts.sender}` : `From ${counts.sender}`);
  else if (counts.to) parts.push(fr ? `À ${counts.to}` : `To ${counts.to}`);
  if (counts.unreadOnly) {
    const lead = fr
      ? `${counts.unread} ${plural(counts.unread, "non lu", "non lus")}`
      : `${counts.unread} ${plural(counts.unread, "unread message", "unread messages")}`;
    parts.push(
      counts.unread === counts.total
        ? lead
        : fr
          ? `${lead} sur ${counts.total} messages`
          : `${lead} of ${counts.total} messages`,
    );
  } else {
    parts.push(`${counts.total} ${plural(counts.total, "message", "messages")}`);
    parts.push(
      fr
        ? `${counts.unread} ${plural(counts.unread, "non lu", "non lus")}`
        : `${counts.unread} unread`,
    );
  }
  if (counts.mailbox === "sent") {
    parts.push(fr ? "dans vos messages envoyés" : "in your sent mail");
  } else if (counts.mailbox === "inbox") {
    parts.push(fr ? "dans votre boîte de réception" : "in your inbox");
  }
  if (counts.sinceDays != null) {
    parts.push(
      fr
        ? `(${counts.sinceDays} derniers jours)`
        : `(last ${counts.sinceDays} days)`,
    );
  }
  return parts.join(", ");
}

// "message"/"messages" spells the same in English and French, so
// the count label needs no language branch.
function messageCountLabel(count: number): string {
  return `${count} ${plural(count, "message", "messages")}`;
}

// The dropped-rows caveat mirrors the bridge's fixed sentence
// (fixed::dropped_rows_note): the form carries only the count, and
// the GUI replaces the bridge text with the form, so without this
// line the caveat would never reach the row-backed surface.
function droppedRowsNote(lang: AnswerLang): string {
  return lang === "fr"
    ? "Une ligne non reconnue a été ignorée."
    : "One unrecognized row was ignored.";
}

function RowLine({
  row,
  lang,
  grouped,
}: {
  row: FormRow;
  lang: AnswerLang;
  grouped: boolean;
}) {
  const fr = lang === "fr";
  const address = row.senderAddress?.trim() || null;
  const who = row.senderDisplay?.trim() || (fr ? "expéditeur inconnu" : "unknown sender");
  const subject = row.subject?.trim() || (fr ? "(sans objet)" : "(no subject)");
  const date = rowDate(row, lang);
  const person = row.kind === "person";
  return (
    <li className={grouped ? "answer-row answer-row-grouped" : "answer-row"}>
      <div className="answer-row-main">
        <span className="answer-row-who">{who}</span>
        {person && row.messageCount != null && (
          <span className="answer-row-count">{messageCountLabel(row.messageCount)}</span>
        )}
        {address && address !== who && (
          <span className="answer-row-address">{address}</span>
        )}
        <span className="answer-row-subject">{subject}</span>
      </div>
      {date && <span className="answer-row-date">{date}</span>}
    </li>
  );
}

// One row plus its note line: a row carries a note when the form's
// notes anchor its index; grouped members sit tight under the row
// sharing their group ordinal.
function RowGroup({
  row,
  form,
  index,
}: {
  row: FormRow;
  form: AnswerForm;
  index: number;
}) {
  const grouped =
    row.group != null && index > 0 && form.rows[index - 1].group === row.group;
  const note = form.notes.find((note) => note.rowIndex === index);
  return (
    <>
      <RowLine row={row} lang={form.lang} grouped={grouped} />
      {note && <li className="answer-row-note">{note.text}</li>}
    </>
  );
}

// The outcome's fixed sentence (no_match, no_tool, undecided,
// unavailable) comes from the backend's Done text — never restated here.
function AnswerFormView({ form, doneText }: { form: AnswerForm; doneText: string }) {
  if (form.rows.length > 0) {
    // Trailing lines the bridge appends after the rows: the plain
    // sender-list path's automated-mail sentence and the narrowed
    // path's dropped-rows caveat (restated from the typed count).
    const tails: string[] = [];
    if (form.plainText) tails.push(form.plainText);
    if (form.droppedRows > 0) tails.push(droppedRowsNote(form.lang));
    return (
      <>
        <ul className="answer-rows">
          {form.rows.map((row, i) => (
            <RowGroup key={i} row={row} form={form} index={i} />
          ))}
        </ul>
        {tails.map((tail) => (
          <div key={tail} className="answer-tail">
            {tail}
          </div>
        ))}
      </>
    );
  }
  if (form.counts) {
    return <p className="answer-count">{countLine(form.counts, form.lang)}</p>;
  }
  if (form.outcome !== "answered") {
    return doneText ? <div className="answer-quiet">{doneText}</div> : null;
  }
  if (form.plainText) {
    return <div className="answer-plain">{form.plainText}</div>;
  }
  return null;
}

export default AnswerFormView;
