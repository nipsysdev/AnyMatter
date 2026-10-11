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

/// The step line under the phase bar: phase, the current item's
/// count, the bare percent, then the live rate and ETA when the card
/// carries them. The ask phase reports counts only — its counter
/// stands still while a question is being answered, so a percent,
/// rate, or ETA would freeze mid-phase.
export function stepLine(card: RunCard): string | null {
  const total = card.total;
  if (total <= 0) return null;
  const current = Math.min(card.done + 1, total);
  const counts = `${String(current)} of ${String(total)}`;
  const percent = String(Math.round((card.done / total) * 100));
  switch (stepPhase(card)) {
    case "extracting":
      return stepParts("extracting", "email", counts, percent, card);
    case "filing":
      return stepParts("filing", "matter", counts, percent, card);
    case "embedding":
      return stepParts("embedding", "message", counts, percent, card);
    case "ask":
      return card.phase === "ask"
        ? `asking · question ${counts}`
        : null;
    default:
      return null;
  }
}

function stepParts(
  phase: string,
  noun: string,
  counts: string,
  percent: string,
  card: RunCard,
): string {
  const parts = [`${phase} · ${noun} ${counts} · ${percent}%`];
  const rate = friendlyRate(card.rate_per_sec, noun);
  if (rate !== null) parts.push(rate);
  if (card.eta_ms !== null && card.eta_ms > 0) parts.push(formatEta(card.eta_ms));
  return parts.join(" · ");
}

/// Speeds read with the item noun carrying the unit: one decimal
/// per-second at 1.0 and above (`2.3 email/s`), per-minute below one
/// per second (`36 email/min`) so a slow drain never reads as
/// `0 email/s`. A zero rate (the ask phase reports none) renders
/// nothing.
function friendlyRate(perSec: number, noun: string): string | null {
  if (perSec <= 0) return null;
  if (perSec >= 1) return `${String(Math.round(perSec * 10) / 10)} ${noun}/s`;
  return `${String(Math.max(1, Math.round(perSec * 60)))} ${noun}/min`;
}

/// Time left reads human: seconds below a minute, whole minutes
/// below an hour, hours with leftover minutes from there
/// (`45 sec left`, `4 min left`, `1h 15min left`).
function formatEta(etaMs: number): string {
  const totalSeconds = Math.round(etaMs / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) {
    return `${String(hours)}h ${String(minutes).padStart(2, "0")}min left`;
  }
  if (minutes > 0) return `${String(minutes)} min left`;
  return `${String(seconds)} sec left`;
}
