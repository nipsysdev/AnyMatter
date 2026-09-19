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
        ? `sur les ${counts.sinceDays} ${plural(counts.sinceDays, "dernier jour", "derniers jours")}`
        : `in the last ${counts.sinceDays} ${plural(counts.sinceDays, "day", "days")}`,
    );
  }
  return parts.join(", ");
}

function RowLine({ row, lang }: { row: FormRow; lang: AnswerLang }) {
  const fr = lang === "fr";
  const address = row.senderAddress?.trim() || null;
  const who = row.senderDisplay?.trim() || (fr ? "expéditeur inconnu" : "unknown sender");
  const subject = row.subject?.trim() || (fr ? "(sans objet)" : "(no subject)");
  const date = rowDate(row, lang);
  return (
    <li className="answer-row">
      <div className="answer-row-main">
        <span className="answer-row-who">{who}</span>
        {address && <span className="answer-row-address">{address}</span>}
        <span className="answer-row-subject">{subject}</span>
      </div>
      {date && <span className="answer-row-date">{date}</span>}
    </li>
  );
}

// The outcome's fixed sentence (no_match, no_tool, undecided,
// unavailable) comes from the backend's Done text — never restated here.
function AnswerFormView({ form, doneText }: { form: AnswerForm; doneText: string }) {
  if (form.rows.length > 0) {
    return (
      <ul className="answer-rows">
        {form.rows.map((row, i) => (
          <RowLine key={i} row={row} lang={form.lang} />
        ))}
      </ul>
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
