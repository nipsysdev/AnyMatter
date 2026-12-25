import { describe, expect, it } from "vitest";
import { cn } from "./utils";

describe("cn conflict merging", () => {
  it("resolves conflicting classes of the same Tailwind variant, last one wins", () => {
    expect(cn("sm:max-w-sm", "sm:max-w-md")).toBe("sm:max-w-md");
    expect(cn("max-w-lg", "max-w-md")).toBe("max-w-md");
  });

  it("resolves a same-variant conflict inside larger class strings, keeping the rest", () => {
    expect(
      cn(
        "fixed grid w-full max-w-[calc(100%-2rem)] sm:max-w-sm",
        "sm:max-w-md",
      ),
    ).toBe("fixed grid w-full max-w-[calc(100%-2rem)] sm:max-w-md");
  });

  it("keeps classes of different variants that do not conflict", () => {
    expect(cn("max-w-md", "sm:max-w-sm")).toBe("max-w-md sm:max-w-sm");
  });
});
