import { Fragment } from "react";
import { verdictClass } from "./format";

// One question's per-repeat verdict words: dotted, colored green for
// correct, red for incorrect, muted for every other outcome.
export function VerdictRuns({ verdicts }: { readonly verdicts: string[] }) {
  return (
    <span className="flex flex-1 flex-wrap items-center gap-x-2 text-sm">
      {verdicts.map((verdict, index) => (
        <Fragment key={index}>
          {index > 0 && <span className="text-neutral-400">·</span>}
          <span className={verdictClass(verdict)}>{verdict}</span>
        </Fragment>
      ))}
    </span>
  );
}
