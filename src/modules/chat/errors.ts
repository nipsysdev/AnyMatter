// The ask path's fixed technical error strings (ask/mod.rs's
// GROUNDED_ASK_FIXED_ERRORS plus the readiness pre-checks) mapped to
// one human sentence and one recovery action in the panel's voice.
// Unknown strings — transport text — fall back to the generic
// sentence so no raw internal vocabulary ever reaches the panel.
export type AskErrorCopy = {
  sentence: string;
  action: string | null;
};

const GENERIC: AskErrorCopy = {
  sentence: "Something went wrong while answering — please try again.",
  action: "Try again",
};

const KNOWN: Record<string, AskErrorCopy> = {
  "ask requires the local model": {
    sentence:
      "AnyMatter only answers using the local model on this Mac, but an external model address is configured.",
    action: null,
  },
  "empty question": {
    sentence: "Type a question first.",
    action: null,
  },
  "store inactive": {
    sentence: "Your local archive isn't responding right now.",
    action: "Restart the app",
  },
  "search failed": {
    sentence: "Something went wrong while looking through what I know.",
    action: "Try again",
  },
  "MLX server is not ready": {
    sentence: "The local model is still waking up.",
    action: "Try again in a moment",
  },
  "MLX server has no base URL": {
    sentence: "The local model is still waking up.",
    action: "Try again in a moment",
  },
  "MLX server failed": {
    sentence: "The local model stopped unexpectedly.",
    action: "Restart the app",
  },
  "no model loaded": {
    sentence: "The local model is still waking up.",
    action: "Try again in a moment",
  },
};

export function describeAskError(raw: string): AskErrorCopy {
  return KNOWN[raw] ?? GENERIC;
}
