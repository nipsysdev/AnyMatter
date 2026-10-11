import type { RunCard } from "../engine/types";

export interface NowLine {
  verb: "Asking" | "Reading" | "Filing";
  text: string;
}

/// One counted value with its unit label: the value renders in
/// tabular numerals, the label muted beside it.
export interface StepMeasure {
  label: string;
  value: string;
}

export interface StepLine {
  phase: string;
  counts: StepMeasure;
  percent: string | null;
  rate: StepMeasure | null;
  eta: StepMeasure | null;
}

/// The card's step vocabulary: an open ask marker promotes the phase
/// even in the poll window before ask-scoped progress lands.
function stepPhase(card: RunCard): string {
  return card.ask !== null ? "ask" : card.phase;
}

/// The last completed unit, phase-scoped: the extraction lens during
/// extraction, the matter lens during filing — only the active
/// phase's own field renders, so the other lens can never pose as
/// current work.
export function nowLine(card: RunCard): NowLine | null {
  if (card.ask !== null) {
    return { verb: "Asking", text: card.ask.question };
  }
  if (card.phase === "extracting" && card.last_email !== null) {
    const text = [card.last_email.sender, card.last_email.subject]
      .filter((part) => part !== "")
      .join(" · ");
    if (text === "") return null;
    return { verb: "Reading", text };
  }
  if (card.phase === "filing" && card.last_matter) {
    return { verb: "Filing", text: card.last_matter };
  }
  return null;
}

/// The structured step line under the phase bar. The ask phase
/// reports counts only — its counter stands still while a question is
/// being answered, so a percent, rate, or ETA would freeze mid-phase.
export function stepLine(card: RunCard): StepLine | null {
  const total = card.total;
  if (total <= 0) return null;
  const counts: StepMeasure = {
    label: "",
    value: `${String(Math.min(card.done + 1, total))} of ${String(total)}`,
  };
  switch (stepPhase(card)) {
    case "extracting":
      return stepMeasures("extracting", "email", counts, card);
    case "filing":
      return stepMeasures("filing", "matter", counts, card);
    case "embedding":
      return stepMeasures("embedding", "message", counts, card);
    case "ask":
      return card.phase === "ask"
        ? { phase: "asking", counts: { ...counts, label: "question" }, percent: null, rate: null, eta: null }
        : null;
    default:
      return null;
  }
}

function stepMeasures(
  phase: string,
  noun: string,
  counts: StepMeasure,
  card: RunCard,
): StepLine {
  return {
    phase,
    counts: { ...counts, label: noun },
    percent: `${String(Math.round((card.done / card.total) * 100))}%`,
    rate: rateMeasure(card.rate_per_sec, noun),
    eta: card.eta_ms !== null ? etaMeasure(card.eta_ms) : null,
  };
}

/// Speeds read with the item noun carrying the unit: one decimal
/// per-second at 1.0 and above (`2.3 email/s`), per-minute below one
/// per second (`36 email/min`) so a slow drain never reads as
/// `0 email/s`. Zero and negative rates (ask reports zero; a bad
/// sample must never print a minus) render nothing.
function rateMeasure(perSec: number, noun: string): StepMeasure | null {
  if (perSec <= 0) return null;
  if (perSec >= 1) {
    return { label: `${noun}/s`, value: String(Math.round(perSec * 10) / 10) };
  }
  return {
    label: `${noun}/min`,
    value: String(Math.max(1, Math.round(perSec * 60))),
  };
}

/// Time left reads human: seconds below a minute, whole minutes
/// below an hour, hours with leftover minutes from there
/// (`45 sec left`, `4 min left`, `1h 15min left`). Non-positive
/// samples render nothing.
function etaMeasure(etaMs: number): StepMeasure | null {
  if (etaMs <= 0) return null;
  const totalSeconds = Math.round(etaMs / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  let value: string;
  if (hours > 0) {
    value = `${String(hours)}h ${String(minutes).padStart(2, "0")}min`;
  } else if (minutes > 0) {
    value = `${String(minutes)} min`;
  } else {
    value = `${String(seconds)} sec`;
  }
  return { label: "left", value };
}
