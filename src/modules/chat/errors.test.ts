import { describe, expect, it } from "vitest";
import { describeAskError } from "./errors";

describe("describeAskError", () => {
  it("maps the fixed readiness strings to warming copy", () => {
    for (const raw of [
      "MLX server is not ready",
      "MLX server has no base URL",
      "no model loaded",
    ]) {
      expect(describeAskError(raw).sentence).toBe(
        "The local model is still waking up.",
      );
    }
  });

  it("tells a failed model apart from a warming one", () => {
    expect(describeAskError("MLX server failed").sentence).toBe(
      "The local model stopped unexpectedly.",
    );
    expect(describeAskError("MLX server failed").action).toBe(
      "Restart the app",
    );
  });

  it("maps the grounded_ask fixed errors to human sentences", () => {
    expect(describeAskError("store inactive").sentence).toBe(
      "Your local archive isn't responding right now.",
    );
    expect(describeAskError("store inactive").action).toBe("Restart the app");
    expect(describeAskError("empty question").sentence).toBe(
      "Type a question first.",
    );
    expect(describeAskError("search failed").action).toBe("Try again");
    expect(describeAskError("ask requires the local model").action).toBeNull();
  });

  it("falls back to the generic sentence for transport text", () => {
    const generic = "Something went wrong while answering — please try again.";
    expect(describeAskError("stream task failed: join error").sentence).toBe(
      generic,
    );
    expect(
      describeAskError("request failed: connection reset by peer").sentence,
    ).toBe(generic);
  });
});
