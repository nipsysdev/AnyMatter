import { describe, expect, it } from "vitest";
import { toError } from "./ipc";

describe("toError", () => {
  it("returns a plain string unchanged, the same result an Error with that message gives", () => {
    expect(toError("store inactive")).toBe("store inactive");
    expect(toError(new Error("store inactive"))).toBe("store inactive");
  });
});
