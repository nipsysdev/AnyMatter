import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { clearMocks } from "@tauri-apps/api/mocks";
import SearchView, { hitMeta, type SearchHit } from "./SearchView";
import { COMMANDS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";

afterEach(() => {
  cleanup();
  clearMocks();
});

function hit(overrides?: Partial<SearchHit>): SearchHit {
  return {
    messageId: "1001",
    mailRowid: "10",
    subject: "Quarterly review",
    sender: "boss@example.test",
    dateReceived: null,
    snippet: "",
    ...overrides,
  };
}

describe("SearchView", () => {
  it("submits the query and lists subject, snippet, and sender per row", async () => {
    const calls = mockCommands((cmd, payload) => {
      if (cmd === COMMANDS.storeSearch) {
        expect((payload as { query: string }).query).toBe("quarterly");
        return Promise.resolve([
          hit({ snippet: "the quokka quarterly numbers" }),
          hit({
            messageId: "1002",
            subject: "Re: Quarterly review",
            sender: "peer@example.test",
            snippet: "attached the quarterly deck",
          }),
        ]);
      }
      return null;
    });
    render(<SearchView />);
    const user = userEvent.setup();

    await user.type(screen.getByLabelText("Search mail"), "quarterly{Enter}");

    await waitFor(() => expect(calls).toContain(COMMANDS.storeSearch));
    expect(await screen.findByText("Quarterly review")).toBeDefined();
    expect(screen.getByText("the quokka quarterly numbers")).toBeDefined();
    expect(screen.getByText("Re: Quarterly review")).toBeDefined();
    expect(screen.getByText("boss@example.test")).toBeDefined();
  });

  it("shows No matches. for an empty result set", async () => {
    mockCommands((cmd) => (cmd === COMMANDS.storeSearch ? Promise.resolve([]) : null));
    render(<SearchView />);
    const user = userEvent.setup();

    await user.type(screen.getByLabelText("Search mail"), "zzz-nothing{Enter}");

    expect(await screen.findByText("No matches.")).toBeDefined();
  });

  it("shows the fixed backend error string when the search rejects", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.storeSearch ? Promise.reject("store inactive") : null,
    );
    render(<SearchView />);
    const user = userEvent.setup();

    await user.type(screen.getByLabelText("Search mail"), "quarterly{Enter}");

    expect(await screen.findByText("store inactive")).toBeDefined();
  });

  it("does not invoke on an empty query", async () => {
    const calls = mockCommands(() => null);
    render(<SearchView />);
    const user = userEvent.setup();

    await user.type(screen.getByLabelText("Search mail"), "{Enter}");

    expect(calls).not.toContain(COMMANDS.storeSearch);
  });
});

describe("hitMeta", () => {
  it("joins sender and date with a middle dot, skipping absent parts", () => {
    const meta = hitMeta(hit({ dateReceived: 1740000500 }));
    expect(meta.startsWith("boss@example.test · ")).toBe(true);
    expect(hitMeta(hit({ sender: null }))).toBe("");
    expect(hitMeta(hit({ sender: null, dateReceived: 1740000500 }))).not.toContain("·");
  });
});
