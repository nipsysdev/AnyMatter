import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import { TauriEvent, emit } from "@tauri-apps/api/event";
import BriefingView, {
  formatAge,
  type BriefingAutomatedRow,
  type BriefingDoc,
  type BriefingPersonRow,
} from "./BriefingView";
import { COMMANDS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";

afterEach(() => {
  cleanup();
  clearMocks();
});

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;

function person(overrides?: Partial<BriefingPersonRow>): BriefingPersonRow {
  return {
    sender: "boss@example.test",
    display: "Boss Person",
    subject: "Quarterly review",
    message_count: 3,
    message_id: "1001",
    date_unix_ms: Date.now() - 5 * MINUTE,
    ...overrides,
  };
}

function automated(
  overrides?: Partial<BriefingAutomatedRow>,
): BriefingAutomatedRow {
  return {
    sender: "orders@shop.example.test",
    display: "Shop Co",
    message_count: 14,
    latest_subject: "Your order has shipped",
    latest_date_unix_ms: Date.now() - 90 * MINUTE,
    ...overrides,
  };
}

function briefingDoc(overrides?: Partial<BriefingDoc>): BriefingDoc {
  return {
    since_unix_ms: Date.now() - 2 * HOUR,
    generated_at_unix_ms: Date.now(),
    people: [person()],
    automated: [automated()],
    ...overrides,
  };
}

describe("BriefingView", () => {
  it("invokes briefing on mount and renders people and automated rows", async () => {
    const calls = mockCommands((cmd) =>
      cmd === COMMANDS.briefing
        ? Promise.resolve(
            briefingDoc({
              people: [
                person(),
                person({
                  sender: "peer@example.test",
                  display: "",
                  subject: "Lunch on Friday",
                  message_count: 1,
                  message_id: "1002",
                  date_unix_ms: Date.now() - 30 * MINUTE,
                }),
              ],
            }),
          )
        : null,
    );
    render(<BriefingView />);

    await waitFor(() => expect(calls).toContain(COMMANDS.briefing));
    expect(await screen.findByText("Since you last looked")).toBeDefined();
    expect(screen.getByText("2h")).toBeDefined();
    expect(screen.getByText("From people")).toBeDefined();
    expect(screen.getByText("Boss Person · Quarterly review · 3")).toBeDefined();
    expect(screen.getByText("5m")).toBeDefined();
    expect(screen.getByText("Automated")).toBeDefined();
    expect(
      screen.getByText("Shop Co · 14 · Your order has shipped"),
    ).toBeDefined();
    expect(screen.getByText("1h")).toBeDefined();
  });

  it("falls back to the address when no display fact exists", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.briefing
        ? Promise.resolve(
            briefingDoc({
              people: [
                person({
                  sender: "stranger@example.test",
                  display: "",
                  subject: "Hello",
                  message_count: 1,
                  message_id: "2001",
                }),
              ],
              automated: [],
            }),
          )
        : null,
    );
    render(<BriefingView />);

    expect(await screen.findByText("stranger@example.test · Hello")).toBeDefined();
  });

  it("omits the count on single-message rows and shows it on multi-message rows", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.briefing
        ? Promise.resolve(
            briefingDoc({
              people: [
                person({ message_count: 1 }),
                person({
                  sender: "peer@example.test",
                  display: "Peer Person",
                  subject: "Re: Quarterly review",
                  message_count: 2,
                  message_id: "1002",
                }),
              ],
              automated: [],
            }),
          )
        : null,
    );
    render(<BriefingView />);

    await screen.findByText("Boss Person · Quarterly review");
    expect(screen.queryByText("Boss Person · Quarterly review · 1")).toBeNull();
    expect(screen.getByText("Peer Person · Re: Quarterly review · 2")).toBeDefined();
  });

  it("renders the overall empty state when both lists are empty", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.briefing
        ? Promise.resolve(briefingDoc({ people: [], automated: [] }))
        : null,
    );
    render(<BriefingView />);

    expect(
      await screen.findByText("Nothing new since you last looked."),
    ).toBeDefined();
    expect(screen.queryByText("From people")).toBeNull();
    expect(screen.queryByText("Automated")).toBeNull();
  });

  it("renders the backend error string when briefing rejects", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.briefing ? Promise.reject("briefing failed") : null,
    );
    render(<BriefingView />);

    expect(await screen.findByText("briefing failed")).toBeDefined();
    expect(screen.queryByText("Since you last looked")).toBeNull();
  });

  it("keeps the last-good rows visible when a focus refresh rejects", async () => {
    let pulls = 0;
    mockCommands((cmd) => {
      if (cmd !== COMMANDS.briefing) return null;
      pulls += 1;
      return pulls === 1
        ? Promise.resolve(briefingDoc())
        : Promise.reject("briefing failed");
    });
    render(<BriefingView />);
    expect(
      await screen.findByText("Boss Person · Quarterly review · 3"),
    ).toBeDefined();

    await emit(TauriEvent.WINDOW_FOCUS);

    expect(await screen.findByText("briefing failed")).toBeDefined();
    expect(screen.getByText("Since you last looked")).toBeDefined();
    expect(screen.getByText("Boss Person · Quarterly review · 3")).toBeDefined();
  });
});

describe("formatAge", () => {
  const now = 1_700_000_000_000;

  it("says just now inside the first minute", () => {
    expect(formatAge(now, now)).toBe("just now");
    expect(formatAge(now - 59_000, now)).toBe("just now");
  });

  it("clamps future dates to just now", () => {
    expect(formatAge(now + 59_000, now)).toBe("just now");
    expect(formatAge(now + 24 * HOUR, now)).toBe("just now");
  });

  it("counts minutes under an hour", () => {
    expect(formatAge(now - MINUTE, now)).toBe("1m");
    expect(formatAge(now - 5 * MINUTE, now)).toBe("5m");
    expect(formatAge(now - 59 * MINUTE, now)).toBe("59m");
  });

  it("counts hours under a day", () => {
    expect(formatAge(now - HOUR, now)).toBe("1h");
    expect(formatAge(now - 2 * HOUR, now)).toBe("2h");
    expect(formatAge(now - 23 * HOUR, now)).toBe("23h");
  });

  it("counts days from a day up", () => {
    expect(formatAge(now - 24 * HOUR, now)).toBe("1d");
    expect(formatAge(now - 3 * 24 * HOUR, now)).toBe("3d");
  });
});
