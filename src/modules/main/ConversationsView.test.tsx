import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { clearMocks } from "@tauri-apps/api/mocks";
import { TauriEvent, emit } from "@tauri-apps/api/event";
import ConversationsView, {
  type ConversationRow,
  type ConversationsDoc,
} from "./ConversationsView";
import { COMMANDS } from "../ipc";
import { mockCommands } from "../../testing/mock-commands";

afterEach(() => {
  cleanup();
  clearMocks();
});

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;

function conversation(overrides?: Partial<ConversationRow>): ConversationRow {
  return {
    conversation_id: "c-1",
    subject: "Quarterly review",
    participants: [
      { address: "boss@example.test", display: "Boss Person" },
      { address: "peer@example.test", display: "Peer Person" },
    ],
    participant_count: 2,
    message_count: 7,
    last_date_unix_ms: Date.now() - 3 * HOUR,
    last_direction: "in",
    ...overrides,
  };
}

function conversationsDoc(
  overrides?: Partial<ConversationsDoc>,
): ConversationsDoc {
  return { conversations: [conversation()], ...overrides };
}

describe("ConversationsView", () => {
  it("invokes conversations on mount and renders subject, participants, and count", async () => {
    const calls = mockCommands((cmd) =>
      cmd === COMMANDS.conversations
        ? Promise.resolve(conversationsDoc())
        : null,
    );
    render(<ConversationsView />);

    await waitFor(() => expect(calls).toContain(COMMANDS.conversations));
    expect(
      await screen.findByText("Quarterly review · Boss Person, Peer Person · 7"),
    ).toBeDefined();
    expect(screen.getByText("3h")).toBeDefined();
  });

  it("caps rendered participants at four and folds the rest into +N from participant_count", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.conversations
        ? Promise.resolve(
            conversationsDoc({
              conversations: [
                conversation({
                  conversation_id: "c-2",
                  subject: "Team lunch",
                  participants: [
                    { address: "amy@example.test", display: "Amy" },
                    { address: "bree@example.test", display: "Bree" },
                    { address: "cal@example.test", display: "Cal" },
                    { address: "dot@example.test", display: "Dot" },
                    { address: "eve@example.test", display: "Eve" },
                  ],
                  participant_count: 8,
                  message_count: 12,
                  last_date_unix_ms: Date.now() - 25 * HOUR,
                  last_direction: "out",
                }),
              ],
            }),
          )
        : null,
    );
    render(<ConversationsView />);

    expect(
      await screen.findByText("Team lunch · Amy, Bree, Cal, Dot, +4 · 12"),
    ).toBeDefined();
    expect(screen.getByText("1d")).toBeDefined();
    expect(screen.queryByText(/Eve/)).toBeNull();
  });

  it("falls back to the address when a participant has no display fact", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.conversations
        ? Promise.resolve(
            conversationsDoc({
              conversations: [
                conversation({
                  conversation_id: "c-3",
                  subject: "Cold outreach",
                  participants: [
                    { address: "raw@example.test", display: "" },
                  ],
                  participant_count: 1,
                  message_count: 2,
                  last_date_unix_ms: Date.now() - 10 * MINUTE,
                }),
              ],
            }),
          )
        : null,
    );
    render(<ConversationsView />);

    expect(
      await screen.findByText("Cold outreach · raw@example.test · 2"),
    ).toBeDefined();
  });

  it("renders the empty state when there are no conversations", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.conversations
        ? Promise.resolve(conversationsDoc({ conversations: [] }))
        : null,
    );
    render(<ConversationsView />);

    expect(await screen.findByText("No active conversations.")).toBeDefined();
  });

  it("renders the backend error string when conversations rejects", async () => {
    mockCommands((cmd) =>
      cmd === COMMANDS.conversations
        ? Promise.reject("conversations failed")
        : null,
    );
    render(<ConversationsView />);

    expect(await screen.findByText("conversations failed")).toBeDefined();
  });

  it("keeps the last-good rows visible when a focus refresh rejects", async () => {
    let pulls = 0;
    mockCommands((cmd) => {
      if (cmd !== COMMANDS.conversations) return null;
      pulls += 1;
      return pulls === 1
        ? Promise.resolve(conversationsDoc())
        : Promise.reject("conversations failed");
    });
    render(<ConversationsView />);
    expect(
      await screen.findByText("Quarterly review · Boss Person, Peer Person · 7"),
    ).toBeDefined();

    await emit(TauriEvent.WINDOW_FOCUS);

    expect(await screen.findByText("conversations failed")).toBeDefined();
    expect(
      screen.getByText("Quarterly review · Boss Person, Peer Person · 7"),
    ).toBeDefined();
  });
});
