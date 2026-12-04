import { act, render, renderHook, screen } from "@testing-library/react-native";
import { ApiError } from "../../lib/api/ApiError";
import { assistantApi } from "../../lib/api/assistantApi";
import { AssistantSystemMessage } from "./AssistantSystemMessage";
import { skillCard, skillRun } from "./assistantSkillTestRecords";
import { useAssistantSkillActions, type SkillActionScope } from "./useAssistantSkillActions";
import type { AssistantMessage } from "./assistantTypes";

jest.mock("@react-native-async-storage/async-storage", () =>
  require("@react-native-async-storage/async-storage/jest/async-storage-mock"),
);
jest.mock("../../theme/ThemeContext", () => {
  const { lightColors } = jest.requireActual("../../theme/mobileTheme");
  return { useTheme: () => ({ colors: lightColors, mode: "light" }) };
});
let mockKeys = 0;
jest.mock("expo-crypto", () => ({ randomUUID: () => `key-${++mockKeys}` }));
jest.mock("../../lib/api/assistantApi", () => ({
  assistantApi: { skillCardAction: jest.fn(), skillRunAction: jest.fn() },
}));
jest.mock("./AssistantAttachmentView", () => ({ AssistantAttachmentView: () => null }));
jest.mock("../../components/AgentAvatar", () => ({ AgentAvatar: () => null }));
jest.mock("./AssistantMessageFooter", () => ({ AssistantMessageTime: () => null }));

const id = `nyxa-${"1".repeat(32)}`;
const other = `nyxa-${"2".repeat(32)}`;
const network = () => new ApiError({ errorKey: "network_error", errorCode: -1, statusCode: 0, message: "offline" });

/** The screen's selection and account, as `useAssistant` tracks them. */
const screenState = { selected: id, epoch: 0, auth: 0 };
const scope: SkillActionScope = {
  begin: (conversationId) => ({ conversationId, epoch: screenState.epoch, authEpoch: screenState.auth }),
  current: (origin) =>
    origin.conversationId === screenState.selected && origin.epoch === screenState.epoch && origin.authEpoch === screenState.auth,
};

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}

beforeEach(() => {
  screenState.selected = id;
  screenState.epoch = 0;
  screenState.auth = 0;
  mockKeys = 0;
  jest.mocked(assistantApi.skillCardAction).mockReset();
  jest.mocked(assistantApi.skillRunAction).mockReset();
});

describe("useAssistantSkillActions", () => {
  it("retries a press after a network failure with the same key, applies the answer and refreshes", async () => {
    const apply = jest.fn();
    const refresh = jest.fn(async () => undefined);
    const { result } = await renderHook(() => useAssistantSkillActions({ conversationId: id, scope, apply, refresh }));
    jest.mocked(assistantApi.skillCardAction).mockRejectedValueOnce(network());
    await act(async () => {
      await result.current.cardAction(skillCard(), "start");
    });
    expect(result.current.state.errors["card-1"]).toBe("Couldn't reach NyxID. Try again.");
    const answer = { outcome: "queued", card: skillCard({ status: "starting", revision: 2 }), run: null };
    jest.mocked(assistantApi.skillCardAction).mockResolvedValueOnce(answer);
    await act(async () => {
      await result.current.cardAction(skillCard({ revision: 19 }), "start");
    });
    const calls = jest.mocked(assistantApi.skillCardAction).mock.calls;
    // The same key and the card's revision on screen when pressed.
    expect(calls[0]).toEqual([id, "card-1", "start", { key: "key-1", revision: 1 }]);
    expect(calls[1]).toEqual([id, "card-1", "start", { key: "key-1", revision: 1 }]);
    expect(apply).toHaveBeenCalledWith(expect.objectContaining({ conversationId: id }), answer);
    expect(result.current.state.errors["card-1"]).toBeUndefined();
    expect(refresh).toHaveBeenCalledWith(id);
    // A later press is a new press.
    jest.mocked(assistantApi.skillCardAction).mockResolvedValueOnce({ ...answer, outcome: "already_started" });
    await act(async () => {
      await result.current.cardAction(skillCard(), "start");
    });
    expect(calls[2]![3]).toEqual({ key: "key-2", revision: 1 });
  });

  it("retains a run press revision after history advances during a network retry", async () => {
    const { result } = await renderHook(() =>
      useAssistantSkillActions({ conversationId: id, scope, apply: jest.fn(), refresh: async () => undefined }),
    );
    jest.mocked(assistantApi.skillRunAction).mockRejectedValueOnce(network());
    await act(async () => { await result.current.runAction(skillRun({ revision: 3 }), "retry"); });
    jest.mocked(assistantApi.skillRunAction).mockResolvedValueOnce({ outcome: "changed", reason: null, run: skillRun({ revision: 23 }) });
    await act(async () => { await result.current.runAction(skillRun({ revision: 23 }), "retry"); });
    const calls = jest.mocked(assistantApi.skillRunAction).mock.calls;
    expect(calls[0]![3]).toEqual({ key: "key-1", revision: 3 });
    expect(calls[1]![3]).toEqual({ key: "key-1", revision: 3 });
  });

  it("sends no key with Not now or Stop, and says a full queue or a stale run in words", async () => {
    const { result } = await renderHook(() =>
      useAssistantSkillActions({ conversationId: id, scope, apply: jest.fn(), refresh: async () => undefined }),
    );
    jest.mocked(assistantApi.skillCardAction).mockResolvedValueOnce({ outcome: "dismissed", card: skillCard({ status: "dismissed" }), run: null });
    jest.mocked(assistantApi.skillRunAction)
      .mockResolvedValueOnce({ outcome: "stopped", reason: null, run: skillRun({ state: "cancelled" }) })
      .mockResolvedValueOnce({ outcome: "queue_full", reason: null, run: skillRun({ state: "cancelled" }) })
      .mockResolvedValueOnce({ outcome: "stale", reason: "pin_removed", run: skillRun({ state: "cancelled" }) });
    await act(async () => {
      await result.current.cardAction(skillCard(), "dismiss");
      await result.current.runAction(skillRun(), "stop");
    });
    expect(jest.mocked(assistantApi.skillCardAction).mock.calls[0]![3]).toBeUndefined();
    expect(jest.mocked(assistantApi.skillRunAction).mock.calls[0]![3]).toBeUndefined();
    await act(async () => {
      await result.current.runAction(skillRun(), "resume");
    });
    expect(result.current.state.notices["run-1"]).toBe(
      "This chat has too much queued work right now. Try again once the agent has caught up.",
    );
    // A keyed run press carries the run's revision on screen.
    expect(jest.mocked(assistantApi.skillRunAction).mock.calls[1]![3]).toEqual({
      key: expect.any(String),
      revision: 2,
    });
    await act(async () => {
      await result.current.runAction(skillRun(), "retry");
    });
    expect(result.current.state.notices["run-1"]).toBe("This skill is no longer attached to the agent.");
  });

  it("says a press found a newer revision in words and applies the current record", async () => {
    const apply = jest.fn();
    const { result } = await renderHook(() =>
      useAssistantSkillActions({ conversationId: id, scope, apply, refresh: async () => undefined }),
    );
    const answer = { outcome: "changed", card: skillCard({ revision: 2 }), run: null };
    jest.mocked(assistantApi.skillCardAction).mockResolvedValueOnce(answer);
    await act(async () => {
      await result.current.cardAction(skillCard(), "start");
    });
    expect(result.current.state.notices["card-1"]).toBe("This changed. Check the latest state and try again.");
    expect(apply).toHaveBeenCalledWith(expect.objectContaining({ conversationId: id }), answer);
  });

  it("adds no run wording when Start finds the card out of date; the card explains itself", async () => {
    const apply = jest.fn();
    const { result } = await renderHook(() =>
      useAssistantSkillActions({ conversationId: id, scope, apply, refresh: async () => undefined }),
    );
    const answer = { outcome: "stale", card: skillCard({ status: "stale", outcome: "pin_removed", revision: 2 }), run: null };
    jest.mocked(assistantApi.skillCardAction).mockResolvedValueOnce(answer);
    await act(async () => {
      await result.current.cardAction(skillCard(), "start");
    });
    expect(apply).toHaveBeenCalledWith(expect.objectContaining({ conversationId: id }), answer);
    expect(result.current.state.notices["card-1"]).toBeUndefined();
    expect(result.current.state.errors["card-1"]).toBeUndefined();
  });

  it("drops a late answer once the owner switched conversations, and clears only its own busy mark", async () => {
    const apply = jest.fn();
    const refresh = jest.fn(async () => undefined);
    const pending = deferred<{ outcome: string; card: ReturnType<typeof skillCard>; run: null }>();
    jest.mocked(assistantApi.skillCardAction).mockReturnValueOnce(pending.promise as never);
    const { result, rerender } = await renderHook(
      ({ conversationId }: { conversationId: string }) => useAssistantSkillActions({ conversationId, scope, apply, refresh }),
      { initialProps: { conversationId: id } },
    );
    let press!: Promise<void>;
    await act(async () => {
      press = result.current.cardAction(skillCard(), "start");
    });
    expect(result.current.state.busyId).toBe("card-1");
    // The owner opens another conversation: its view shows none of A's press.
    screenState.selected = other;
    screenState.epoch += 1;
    await rerender({ conversationId: other });
    expect(result.current.state.busyId).toBeUndefined();
    pending.resolve({ outcome: "queued", card: skillCard({ status: "starting", revision: 2 }), run: null });
    await act(async () => {
      await press;
    });
    expect(apply).not.toHaveBeenCalled();
    expect(refresh).not.toHaveBeenCalled();
    expect(result.current.state).toEqual({ notices: {}, errors: {} });
    // Back in A (a new selection): no stuck busy mark and no stale notice.
    screenState.selected = id;
    screenState.epoch += 1;
    await rerender({ conversationId: id });
    expect(result.current.state.busyId).toBeUndefined();
    expect(result.current.state.notices["card-1"]).toBeUndefined();
  });

  it("drops a late answer or failure once the account changed", async () => {
    const apply = jest.fn();
    const answered = deferred<{ outcome: string; reason: null; run: ReturnType<typeof skillRun> }>();
    const failed = deferred<never>();
    jest.mocked(assistantApi.skillRunAction).mockReturnValueOnce(answered.promise as never);
    jest.mocked(assistantApi.skillCardAction).mockReturnValueOnce(failed.promise as never);
    const { result } = await renderHook(() =>
      useAssistantSkillActions({ conversationId: id, scope, apply, refresh: async () => undefined }),
    );
    let run!: Promise<void>;
    let card!: Promise<void>;
    await act(async () => {
      run = result.current.runAction(skillRun(), "resume");
      card = result.current.cardAction(skillCard(), "start");
    });
    // Signed out and back in (another account) on the same conversation ID.
    screenState.auth += 1;
    answered.resolve({ outcome: "queued", reason: null, run: skillRun({ revision: 2 }) });
    failed.reject(network());
    await act(async () => {
      await run;
      await card;
    });
    expect(apply).not.toHaveBeenCalled();
    expect(result.current.state.notices).toEqual({});
    expect(result.current.state.errors).toEqual({});
    expect(result.current.state.busyId).toBeUndefined();
  });

  it("translates refusals from status and error key, never from the message", async () => {
    const { result } = await renderHook(() =>
      useAssistantSkillActions({ conversationId: id, scope, apply: jest.fn(), refresh: async () => undefined }),
    );
    jest.mocked(assistantApi.skillCardAction).mockRejectedValueOnce(
      new ApiError({ errorKey: "security_readiness_unavailable", errorCode: 12900, statusCode: 503, message: "x" }),
    );
    await act(async () => {
      await result.current.cardAction(skillCard(), "start");
    });
    expect(result.current.state.errors["card-1"]).toBe("NyxID is finishing an update. Try again in a minute.");
  });
});

describe("skill action lines in the transcript", () => {
  const event = (fields: Partial<AssistantMessage> = {}): AssistantMessage => ({
    id: "e", seq: 3, turn_id: "t", role: "event", text: "NyxID events (authored by NyxID; only a quoted owner message is a request from the user):\n- Some newer server wording.",
    status: "completed", error_code: null, created_at: "2026-11-16T10:00:00Z", activities: [], attachments: [],
    ...fields,
  });

  it("shows only the translated skill lines of an event they admitted", async () => {
    await render(<AssistantSystemMessage message={event()} skillLines={["You started research-to-github-issue."]} onOpenAutomations={jest.fn()} />);
    expect(screen.getByText("You started research-to-github-issue.")).toBeTruthy();
    expect(screen.queryByText(/newer server wording/)).toBeNull();
  });

  it("renders older events without skill lines exactly as before", async () => {
    await render(<AssistantSystemMessage message={event()} onOpenAutomations={jest.fn()} />);
    expect(screen.getByText(/newer server wording/)).toBeTruthy();
  });
});
