import { render, screen } from "@testing-library/react-native";
import { FlatList, Text } from "react-native";
import {
  longMarkdownPrefix, longMarkdownTail, longTranscriptSize,
  longTranscriptPageSize, transcriptFixtureText,
} from "../../../../shared/assistantStreamingFixtures";
import { assistantLiveRow, savedReplyKeys, type ReplyRenderIdentity } from "./assistantLiveRow";
import { AssistantTranscriptRow, type TranscriptMessage } from "./AssistantTranscriptRow";

const conversationId = "nyxa-" + "a".repeat(32);
const now = "2026-12-11T00:00:00Z";
const history = Array.from({ length: longTranscriptSize }, (_, index): TranscriptMessage => ({
  id: `message-${index + 1}`, seq: index + 1, turn_id: `turn-${Math.floor(index / 2)}`,
  role: index % 2 ? "assistant" : "user", text: transcriptFixtureText(index + 1),
  status: "completed", created_at: now, error_code: null, activities: [], attachments: [],
}));

it("keeps one cell and its mounted reply across a changed ID without rendering history", async () => {
  const current = { conversationId, turnId: "active-turn", messageId: "sse-reply", localReplyKey: "client-key", cursor: 8, textCursor: 8, blocks: [] };
  const staleTurn = {
    turn_id: current.turnId, started_at: now, activities: [], attachments: [],
    reply: { message_id: current.messageId, cursor: 5, block_id: "b", text: "Stale text" },
  };
  let text = longMarkdownPrefix + longMarkdownTail[0];
  const rendered = jest.fn((item: TranscriptMessage) => <Text testID={item.renderKey ?? item.id}>{item.text}</Text>);
  const observed = new Map<string, ReplyRenderIdentity>();

  const active = () => {
    const row = assistantLiveRow(conversationId, history, staleTurn, {
      ...current, blocks: [{ id: "b", index: 0, text }],
    })!;
    observed.set(current.turnId, { key: row.renderKey, messageId: current.messageId });
    return { ...row.message, renderKey: row.renderKey };
  };
  const list = (data: TranscriptMessage[]) => {
    const saved = savedReplyKeys(conversationId, data, observed);
    return (
      <FlatList
        data={data}
        initialNumToRender={data.length}
        keyExtractor={(item) => item.renderKey ?? saved.get(item.id) ?? item.id}
        renderItem={({ item, index }) => (
          <AssistantTranscriptRow
            item={item} previous={data[index - 1]} render={rendered}
            retryDisabled={false} checkDisabled={false}
          />
        )}
      />
    );
  };
  const live = active();
  const loaded = history.slice(longTranscriptPageSize);
  const view = await render(list([...loaded, live]));
  const mounted = screen.getByTestId(live.renderKey);
  rendered.mockClear();
  for (const chunk of longMarkdownTail.slice(1)) {
    text += chunk;
    await view.rerender(list([...loaded, active()]));
  }
  expect(rendered.mock.calls.map(([item]) => item.id)).toEqual(Array(3).fill(current.messageId));
  await view.rerender(list([...history, active()]));
  expect(screen.getByTestId(live.renderKey)).toBe(mounted);
  rendered.mockClear();

  const durable = { ...live, renderKey: undefined, id: "durable-reply", text, seq: 81 };
  const saved = [...history, durable];
  expect(assistantLiveRow(conversationId, saved, staleTurn, current)).toBeUndefined();
  expect(assistantLiveRow("other", [], undefined, current)).toBeUndefined();
  await view.rerender(list(saved));
  expect(rendered.mock.calls.map(([item]) => item.id)).toEqual([durable.id]);
  expect(screen.getAllByText(text)).toHaveLength(1);
  // The durable row uses its API ID inside the same keyed cell.
  expect(screen.getByTestId(durable.id)).toBe(mounted);
});

it("uses a newer checkpoint only when it belongs to the same live reply", () => {
  const live = {
    conversationId, turnId: "turn", messageId: "live", cursor: 9, textCursor: 7,
    blocks: [{ id: "b", index: 0, text: "Live" }],
  };
  const turn = {
    turn_id: "turn", started_at: now, activities: [], attachments: [],
    reply: { message_id: "live", cursor: 8, block_id: "b", text: "Caught up" },
  };
  expect(assistantLiveRow(conversationId, [], turn, live)?.message.text).toBe("Caught up");
  expect(assistantLiveRow(conversationId, [], { ...turn, reply: { ...turn.reply, message_id: "another" } }, live)?.message.text).toBe("Live");
});
