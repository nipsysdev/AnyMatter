import { describe, expect, it } from "vitest";
import {
  ACCOUNT_CLOSE_CONDITION,
  closeConditionMet,
} from "./closeCondition";
import type { JobId, JobPhase, JobProgress } from "../jobs/store";

function job(id: JobId, phase: JobPhase): JobProgress {
  return { id, phase, processed: 0, total: 0, updatedAtUnixMs: 0 };
}

function closeInput(
  overrides?: Partial<Parameters<typeof closeConditionMet>[1]>,
): Parameters<typeof closeConditionMet>[1] {
  return {
    importDone: false,
    embedding: null,
    ...overrides,
  };
}

describe("closeConditionMet", () => {
  it("defaults to messages_read — the import finished", () => {
    expect(ACCOUNT_CLOSE_CONDITION).toBe("messages_read");
    expect(closeConditionMet(ACCOUNT_CLOSE_CONDITION, closeInput())).toBe(
      false,
    );
    expect(
      closeConditionMet(ACCOUNT_CLOSE_CONDITION, closeInput({ importDone: true })),
    ).toBe(true);
  });

  it("holds for the index instead when the condition is index_complete", () => {
    expect(
      closeConditionMet(
        "index_complete",
        closeInput({
          importDone: true,
          embedding: job("embedding_backfill", "running"),
        }),
      ),
    ).toBe(false);
    expect(
      closeConditionMet(
        "index_complete",
        closeInput({
          importDone: true,
          embedding: job("embedding_backfill", "done"),
        }),
      ),
    ).toBe(true);
  });
});
