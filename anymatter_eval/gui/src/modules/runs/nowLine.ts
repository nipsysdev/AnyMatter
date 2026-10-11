import type { RunCard } from "../engine/types";

export interface NowLine {
  verb: "Asking" | "Reading" | "Filing";
  text: string;
}

/// The card's step vocabulary: an open ask marker promotes the phase
/// even in the poll window before ask-scoped progress lands.
function stepPhase(card: RunCard): string {
  return card.ask !== null ? "ask" : card.phase;
}

/// The current work item, phase-scoped: only the active phase's own
/// field renders, so a mirror still carrying the previous phase's
/// email or matter can never pose as the current work.
export function nowLine(card: RunCard): NowLine | null {
  if (card.ask !== null) {
    return { verb: "Asking", text: card.ask.question };
  }
  if (card.phase === "extracting" && card.current_email !== null) {
    const text = [card.current_email.sender, card.current_email.subject]
      .filter((part) => part !== "")
      .join(" · ");
    if (text === "") return null;
    return { verb: "Reading", text };
  }
  if (card.phase === "filing" && card.current_matter) {
    return { verb: "Filing", text: card.current_matter };
  }
  return null;
}

/// The step line under the phase bar: phase, then the current item's
/// count, then the bare percent. The ask phase reports counts only —
/// its counter stands still while a question is being answered, so a
/// percent would freeze mid-phase.
export function stepLine(card: RunCard): string | null {
  const total = card.total;
  if (total <= 0) return null;
  const current = Math.min(card.done + 1, total);
  const counts = `${String(current)} of ${String(total)}`;
  const percent = ` · ${String(Math.round((card.done / total) * 100))}%`;
  switch (stepPhase(card)) {
    case "extracting":
      return `extracting · email ${counts}${percent}`;
    case "filing":
      return `filing · matter ${counts}${percent}`;
    case "embedding":
      return `embedding · message ${counts}${percent}`;
    case "ask":
      return card.phase === "ask"
        ? `asking · question ${counts}`
        : null;
    default:
      return null;
  }
}
