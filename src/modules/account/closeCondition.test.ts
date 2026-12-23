import { describe, expect, it } from "vitest";
import {
  ACCOUNT_CLOSE_CONDITION,
  closeConditionMet,
} from "./closeCondition";

function closeInput(
  overrides?: Partial<Parameters<typeof closeConditionMet>[1]>,
): Parameters<typeof closeConditionMet>[1] {
  return {
    importDone: false,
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
});
