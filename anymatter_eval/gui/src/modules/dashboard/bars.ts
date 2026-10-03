// The prod-ready bars: the score each capability must reach (and
// hold) for the product to count as production-ready. These are
// owner-ratified product decisions, changed by commit — the app
// displays them but never edits them.
export const PROD_READY_BARS: Record<string, number> = {
  classification: 0.9,
  threading: 0.9,
  matters: 0.8,
  extraction: 0.75,
  resolution: 0.75,
  ask: 0.7,
};

// The violation-count capability is ready only at zero violations;
// there is no tolerable amount of invented facts.
export const TRUST_VIOLATION_BAR = 0;
