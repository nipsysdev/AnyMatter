import { describe, expect, it } from "vitest";
import { closeConditionMet } from "./closeCondition";

describe("closeConditionMet", () => {
  it("closes once the import finished", () => {
    expect(closeConditionMet({ importDone: false })).toBe(false);
    expect(closeConditionMet({ importDone: true })).toBe(true);
  });
});
