import type { RunCard } from "../engine/types";

export interface NowLine {
  verb: "Asking" | "Reading" | "Filing";
  qid: string | null;
  text: string;
}

export function nowLine(card: RunCard): NowLine | null {
  if (card.ask !== null && card.ask.question !== "") {
    return {
      verb: "Asking",
      qid: card.ask.qid === "" ? null : card.ask.qid,
      text: card.ask.question,
    };
  }
  if (card.current_email !== null) {
    const text = [card.current_email.sender, card.current_email.subject]
      .filter((part) => part !== "")
      .join(" · ");
    if (text === "") return null;
    return { verb: "Reading", qid: null, text };
  }
  if (card.current_matter !== null && card.current_matter !== "") {
    return { verb: "Filing", qid: null, text: card.current_matter };
  }
  return null;
}
