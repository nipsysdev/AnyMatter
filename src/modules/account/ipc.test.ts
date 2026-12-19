import { describe, expect, it } from "vitest";
import { ACCOUNT_ERROR_CODES, accountErrorCode } from "./ipc";

describe("accountErrorCode", () => {
  it("recognizes every declared stable code from a plain string rejection", () => {
    for (const code of ACCOUNT_ERROR_CODES) {
      expect(accountErrorCode(code)).toBe(code);
    }
  });

  it("reads the code out of an Error rejection", () => {
    expect(accountErrorCode(new Error("source_exists"))).toBe("source_exists");
  });

  it("returns null for anything else — prose errors carry no code", () => {
    expect(accountErrorCode("store reset is not allowed from this window")).toBeNull();
    expect(accountErrorCode(new Error("import task failed: cancelled"))).toBeNull();
    expect(accountErrorCode(undefined)).toBeNull();
    expect(accountErrorCode({ code: "source_exists" })).toBeNull();
  });
});
