vi.mock("./composer-editor", () => import("./composer-editor.test-support"));
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useAssistantDraftStore } from "@/stores/assistant-draft-store";
import { ChatComposer } from "./chat-composer";

const baseProps = {
  draftKey: "test-draft",
  active: false,
  sending: false,
  ownerUserId: "user-1",
  onSend: vi.fn().mockResolvedValue(undefined),
  onStop: vi.fn().mockResolvedValue(undefined),
};

describe("ChatComposer drafts", () => {
  it("accepts pasted clipboard items when files is empty", () => {
    const onFiles = vi.fn();
    render(<ChatComposer {...baseProps} onFiles={onFiles} />);
    const file = new File(["png"], "image.png", { type: "image/png" });
    fireEvent.paste(screen.getByRole("textbox"), {
      clipboardData: { files: [], items: [{ getAsFile: () => file }] },
    });
    expect(onFiles).toHaveBeenCalledWith([expect.objectContaining({ name: "pasted-image-1.png" })]);
  });
  it("says a message sent during a reply steers it, with Stop beside a labelled Steer button", () => {
    const { container } = render(
      <ChatComposer {...baseProps} draftKey="steer" active allowActiveInput activePlaceholder="Guide this running reply…" />,
    );
    expect(container.querySelector("[data-steering-hint]")).toHaveTextContent("steers this reply");
    expect(screen.queryByRole("button", { name: "Send steering instruction" })).not.toBeInTheDocument();
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "Focus on this" } });
    expect(screen.getByRole("button", { name: "Send steering instruction" })).toHaveTextContent("Steer");
    expect(screen.getByRole("button", { name: "Stop assistant turn" })).toBeInTheDocument();
  });
  it("names each pasted image uniquely across pastes and keeps its format", () => {
    const onFiles = vi.fn();
    render(<ChatComposer {...baseProps} onFiles={onFiles} />);
    const paste = (file: File) =>
      fireEvent.paste(screen.getByRole("textbox"), {
        clipboardData: { files: [], items: [{ getAsFile: () => file }] },
      });
    paste(new File(["jpg"], "", { type: "image/jpeg" }));
    paste(new File(["jpg"], "image.jpeg", { type: "image/jpeg" }));
    paste(new File(["gif"], "image.gif", { type: "image/gif" }));
    paste(new File(["webp"], "", { type: "image/webp" }));
    paste(new File(["named"], "diagram.png", { type: "image/png" }));
    const pasted = onFiles.mock.calls.map((call) => (call[0] as File[]).map((file) => [file.name, file.type]));
    expect(pasted).toEqual([
      [["pasted-image-1.jpg", "image/jpeg"]],
      [["pasted-image-2.jpg", "image/jpeg"]],
      [["pasted-image-3.gif", "image/gif"]],
      [["pasted-image-4.webp", "image/webp"]],
      [["diagram.png", "image/png"]],
    ]);
  });
  beforeEach(() => {
    vi.useFakeTimers();
    localStorage.clear();
    useAssistantDraftStore.setState({ ownerUserId: null, drafts: {} });
    baseProps.onSend.mockClear();
    baseProps.onStop.mockClear();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("debounces typing into the active chat draft", () => {
    render(<ChatComposer {...baseProps} draftKey="conv:one" />);
    const input = screen.getByRole("textbox");
    fireEvent.change(input, { target: { value: "Half a question" } });

    act(() => vi.advanceTimersByTime(299));
    expect(useAssistantDraftStore.getState().getDraft("conv:one")).toBe("");
    act(() => vi.advanceTimersByTime(1));
    expect(useAssistantDraftStore.getState().getDraft("conv:one")).toBe(
      "Half a question",
    );
  });

  it("flushes the outgoing chat and restores the incoming chat without bleed", () => {
    const store = useAssistantDraftStore.getState();
    store.saveDraft("user-1", "conv:one", "Original one");
    store.saveDraft("user-1", "conv:two", "Draft two");
    const { rerender } = render(
      <ChatComposer {...baseProps} draftKey="conv:one" />,
    );
    const input = screen.getByRole("textbox");
    expect(input).toHaveValue("Original one");

    fireEvent.change(input, { target: { value: "Edited one" } });
    rerender(<ChatComposer {...baseProps} draftKey="conv:two" />);

    expect(useAssistantDraftStore.getState().getDraft("conv:one")).toBe(
      "Edited one",
    );
    expect(screen.getByRole("textbox")).toHaveValue("Draft two");
  });

  it("clears the draft at dispatch and does not restore it after stop", async () => {
    useAssistantDraftStore
      .getState()
      .saveDraft("user-1", "conv:one", "Send this");
    render(<ChatComposer {...baseProps} draftKey="conv:one" />);

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    });

    expect(baseProps.onSend).toHaveBeenCalledWith("Send this");
    expect(useAssistantDraftStore.getState().getDraft("conv:one")).toBe("");
    expect(screen.getByRole("textbox")).toHaveValue("");
  });

  it.each(["click", "Enter"])("refuses %s before clearing editor or persisted draft", async (method) => {
    useAssistantDraftStore.getState().saveDraft("user-1", "guarded", "Keep this draft");
    const beforeSend = vi.fn(() => false);
    const clear = vi.spyOn(useAssistantDraftStore.getState(), "clearDraft");
    const changes: string[] = [];
    const unsubscribe = useAssistantDraftStore.subscribe((state) => changes.push(state.getDraft("guarded")));
    const { unmount } = render(<ChatComposer {...baseProps} draftKey="guarded" beforeSend={beforeSend} />);
    if (method === "click") fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    else fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter", code: "Enter" });
    expect(beforeSend).toHaveBeenCalledOnce();
    expect(clear).not.toHaveBeenCalled();
    expect(baseProps.onSend).not.toHaveBeenCalled();
    expect(screen.getByRole("textbox")).toHaveValue("Keep this draft");
    expect(useAssistantDraftStore.getState().getDraft("guarded")).toBe("Keep this draft");
    expect(changes).not.toContain("");
    unmount();
    expect(useAssistantDraftStore.getState().getDraft("guarded")).toBe("Keep this draft");
    unsubscribe();
    clear.mockRestore();
  });

  it("keeps the composer writable for an active typed task and sends steering", async () => {
    const onSend = vi.fn().mockResolvedValue(undefined);
    render(
      <ChatComposer
        {...baseProps}
        active
        allowActiveInput
        draftKey="conv:typed-task"
        onSend={onSend}
      />,
    );

    const input = screen.getByRole("textbox");
    expect(input).toBeEnabled();
    expect(input).toHaveAttribute("placeholder", "Steer active task...");
    fireEvent.change(input, {
      target: { value: "Keep the completed search results" },
    });
    await act(async () => {
      fireEvent.click(
        screen.getByRole("button", { name: "Send steering instruction" }),
      );
    });

    expect(onSend).toHaveBeenCalledWith("Keep the completed search results");
    expect(baseProps.onStop).not.toHaveBeenCalled();
  });

  it("explains and enforces a read-only legacy conversation", () => {
    render(<ChatComposer {...baseProps} disabled draftKey="conv:chatc-legacy" />);

    expect(screen.getByRole("textbox")).toBeDisabled();
    expect(screen.getByRole("textbox")).toHaveAttribute(
      "placeholder",
      "This conversation is read-only.",
    );
    expect(screen.queryByRole("button", { name: "Send message" })).not.toBeInTheDocument();
  });

  it("restores the typed text and draft when the send rejects [guard]", async () => {
    // A dead backend must not eat the message: a rejected send puts the text
    // back in the field and re-saves the draft, so retry is one keypress.
    const onSend = vi.fn().mockRejectedValue(new Error("backend down"));
    render(<ChatComposer {...baseProps} onSend={onSend} draftKey="conv:one" />);
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "Keep me" },
    });

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    });

    expect(onSend).toHaveBeenCalledWith("Keep me");
    expect(screen.getByRole("textbox")).toHaveValue("Keep me");
    expect(screen.getByRole("textbox")).toBeEnabled();
  });

  it.each([
    [true, ""],
    [false, "Keep me"],
  ])("after a send failure admitted by the server (%s) leaves the field with %j", async (admitted, expected) => {
    const failure = Object.assign(new Error("The connection was interrupted."), admitted ? { admitted: true } : {});
    const onSend = vi.fn().mockRejectedValue(failure);
    render(<ChatComposer {...baseProps} onSend={onSend} draftKey="conv:one" />);
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "Keep me" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    });
    act(() => vi.advanceTimersByTime(300));
    expect(onSend).toHaveBeenCalledWith("Keep me");
    expect(screen.getByRole("textbox")).toHaveValue(expected);
    expect(useAssistantDraftStore.getState().getDraft("conv:one")).toBe(expected);
  });

  it("flushes immediately on unmount", () => {
    const { unmount } = render(
      <ChatComposer {...baseProps} draftKey="screen:/keys" />,
    );
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "Uncreated chat draft" },
    });
    unmount();

    expect(useAssistantDraftStore.getState().getDraft("screen:/keys")).toBe(
      "Uncreated chat draft",
    );
  });

  it("cancels the message and its saved draft on request, keeping the caret and other drafts", () => {
    vi.useFakeTimers();
    try {
      const { saveDraft, getDraft } = useAssistantDraftStore.getState();
      saveDraft("user-1", "conv:other", "Another thread");
      const { rerender, unmount } = render(<ChatComposer {...baseProps} draftKey="screen:home" writeRequest={0} clearRequest={0} />);
      for (const request of [1, 2]) {
        fireEvent.change(screen.getByRole("textbox"), { target: { value: `Typed ${String(request)}` } });
        screen.getByRole("textbox").blur();
        rerender(<ChatComposer {...baseProps} draftKey="screen:home" writeRequest={request} clearRequest={request} />);
        expect(screen.getByRole("textbox")).toHaveValue("");
        expect(screen.getByRole("textbox")).toHaveFocus();
        // A save that was still waiting does not bring it back.
        act(() => vi.runAllTimers());
        expect(getDraft("screen:home")).toBe("");
      }
      unmount();
      expect(getDraft("screen:home")).toBe("");
      expect(getDraft("conv:other")).toBe("Another thread");
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not resurrect a draft when the store is cleared before unmount", () => {
    const { unmount } = render(
      <ChatComposer {...baseProps} draftKey="conv:one" />,
    );
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "Private draft" },
    });

    useAssistantDraftStore.getState().clear();
    unmount();

    expect(useAssistantDraftStore.getState()).toMatchObject({
      ownerUserId: null,
      drafts: {},
    });
    expect(localStorage.getItem("nyxid.assistant_drafts")).toBeNull();
  });

  it("does not restore the prior owner when dispatch races with logout", async () => {
    render(<ChatComposer {...baseProps} draftKey="conv:one" />);
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "Private draft" },
    });
    useAssistantDraftStore.getState().clear();

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    });

    expect(useAssistantDraftStore.getState()).toMatchObject({
      ownerUserId: null,
      drafts: {},
    });
    expect(localStorage.getItem("nyxid.assistant_drafts")).toBeNull();
  });

  it("flushes immediately before the page unloads", () => {
    render(<ChatComposer {...baseProps} draftKey="screen:/nodes" />);
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "Persist before reload" },
    });
    window.dispatchEvent(new Event("beforeunload"));

    expect(useAssistantDraftStore.getState().getDraft("screen:/nodes")).toBe(
      "Persist before reload",
    );
  });
});

function renderImeComposer() {
  const onSend = vi.fn().mockResolvedValue(undefined);
  render(
    <ChatComposer
      active={false}
      sending={false}
      ownerUserId="user-1"
      draftKey="conv:ime"
      onSend={onSend}
      onStop={vi.fn().mockResolvedValue(undefined)}
    />,
  );
  return {
    composer: screen.getByPlaceholderText("Message NyxID Assistant..."),
    onSend,
  };
}

describe("ChatComposer IME handling", () => {
  beforeEach(() => {
    localStorage.clear();
    useAssistantDraftStore.setState({ ownerUserId: null, drafts: {} });
  });

  it("lets Enter commit an active IME composition without sending", async () => {
    const { composer, onSend } = renderImeComposer();
    fireEvent.change(composer, { target: { value: "workfl" } });

    fireEvent.compositionStart(composer);
    fireEvent.keyDown(composer, { key: "Enter", code: "Enter" });

    expect(onSend).not.toHaveBeenCalled();
    expect(composer).toHaveValue("workfl");

    fireEvent.compositionEnd(composer);
    fireEvent.keyDown(composer, { key: "Enter", code: "Enter" });

    await waitFor(() => expect(onSend).toHaveBeenCalledWith("workfl"));
    expect(composer).toHaveValue("");
  });

  it("also honors the native composing flag when composition events are unavailable", () => {
    const { composer, onSend } = renderImeComposer();
    fireEvent.change(composer, { target: { value: "workflow" } });

    fireEvent.keyDown(composer, {
      key: "Enter",
      code: "Enter",
      isComposing: true,
    });

    expect(onSend).not.toHaveBeenCalled();
    expect(composer).toHaveValue("workflow");
  });

  it("does not send legacy IME key events reported with key code 229", () => {
    const { composer, onSend } = renderImeComposer();
    fireEvent.change(composer, { target: { value: "workflow" } });

    fireEvent.keyDown(composer, {
      key: "Enter",
      code: "Enter",
      keyCode: 229,
    });

    expect(onSend).not.toHaveBeenCalled();
    expect(composer).toHaveValue("workflow");
  });
});

/**
 * Park focus on the body, the way a browser does when the element holding it
 * is disabled. jsdom's `blur()` is a no-op on a disabled element, so focus a
 * throwaway node and remove it instead.
 */
function dropFocusToBody() {
  const scratch = document.createElement("button");
  document.body.append(scratch);
  scratch.focus();
  scratch.remove();
}

describe("ChatComposer focus", () => {
  beforeEach(() => {
    localStorage.clear();
    useAssistantDraftStore.setState({ ownerUserId: null, drafts: {} });
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("holds focus as soon as the chat is on screen", () => {
    render(<ChatComposer {...baseProps} draftKey="conv:one" />);

    expect(screen.getByRole("textbox")).toHaveFocus();
  });

  it("follows the reader into a newly selected conversation, caret last", () => {
    useAssistantDraftStore
      .getState()
      .saveDraft("user-1", "conv:two", "Half-written");
    const { rerender } = render(
      <ChatComposer {...baseProps} draftKey="conv:one" focusRequest={1} />,
    );
    // Selecting a conversation means clicking its sidebar row, so the composer
    // has to take focus back off whatever was clicked.
    const elsewhere = document.createElement("button");
    document.body.append(elsewhere);
    elsewhere.focus();
    expect(elsewhere).toHaveFocus();

    rerender(
      <ChatComposer {...baseProps} draftKey="conv:two" focusRequest={2} />,
    );

    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(textarea).toHaveFocus();
    expect(textarea.selectionStart).toBe("Half-written".length);
    expect(textarea.selectionEnd).toBe("Half-written".length);
    elsewhere.remove();
  });

  it("still lands in the new conversation when the old one was mid-turn", () => {
    // Selecting away from a running turn changes `active` and the selection in
    // one render. Reading that as "a turn just ended" would apply the
    // leave-focus-alone rule to the sidebar row the reader just clicked.
    const { rerender } = render(
      <ChatComposer
        {...baseProps}
        active
        draftKey="conv:one"
        focusRequest={1}
      />,
    );
    const sidebarRow = document.createElement("button");
    document.body.append(sidebarRow);
    sidebarRow.focus();

    rerender(
      <ChatComposer {...baseProps} draftKey="conv:two" focusRequest={2} />,
    );

    expect(screen.getByRole("textbox")).toHaveFocus();
    sidebarRow.remove();
  });

  it("holds a focus request that arrives while a turn owns the field", () => {
    // A conversation selected while its own turn is still running cannot take
    // focus yet — the request has to survive until the field comes back.
    const { rerender } = render(
      <ChatComposer
        {...baseProps}
        active
        draftKey="conv:one"
        focusRequest={1}
      />,
    );
    rerender(
      <ChatComposer
        {...baseProps}
        active
        draftKey="conv:two"
        focusRequest={2}
      />,
    );
    expect(screen.getByRole("textbox")).not.toHaveFocus();

    rerender(
      <ChatComposer {...baseProps} draftKey="conv:two" focusRequest={2} />,
    );

    expect(screen.getByRole("textbox")).toHaveFocus();
  });

  it("ignores a draft-key change nobody asked for", () => {
    // Canonical-id repair, confirmed-stale cleanup and the first send's
    // migration all rewrite the URL on their own. None of them is a request to
    // start typing, so focus must stay where the reader put it.
    const { rerender } = render(
      <ChatComposer {...baseProps} draftKey="conv:source" focusRequest={1} />,
    );
    const themeToggle = document.createElement("button");
    document.body.append(themeToggle);
    themeToggle.focus();

    rerender(
      <ChatComposer
        {...baseProps}
        draftKey="conv:canonical"
        focusRequest={1}
      />,
    );

    expect(themeToggle).toHaveFocus();
    expect(screen.getByRole("textbox")).not.toHaveFocus();
    themeToggle.remove();
  });

  it("still claims parked focus when the chat changes under browser Back", () => {
    // History navigation moves between conversations without remounting the
    // composer and without a request. Nobody is holding focus, so taking it is
    // free — and leaving the caret out of the composer is the whole complaint.
    const { rerender } = render(
      <ChatComposer {...baseProps} draftKey="conv:one" focusRequest={1} />,
    );
    dropFocusToBody();

    rerender(
      <ChatComposer {...baseProps} draftKey="conv:two" focusRequest={1} />,
    );

    expect(screen.getByRole("textbox")).toHaveFocus();
  });

  it("does not restore focus to a reader who scrolled off during the turn", () => {
    // Sending with Enter means the composer held focus, so the turn owes it
    // back — until the reader scrolls the transcript or selects an answer.
    // Those leave `activeElement` on the body, exactly like the disable did,
    // so DOM focus alone cannot tell the two apart.
    const { rerender } = render(
      <ChatComposer {...baseProps} draftKey="conv:one" />,
    );
    expect(screen.getByRole("textbox")).toHaveFocus();

    rerender(<ChatComposer {...baseProps} active draftKey="conv:one" />);
    dropFocusToBody();
    document.body.dispatchEvent(new Event("wheel", { bubbles: true }));

    rerender(<ChatComposer {...baseProps} draftKey="conv:one" />);

    expect(screen.getByRole("textbox")).not.toHaveFocus();
  });

  it("drops a held request once the reader goes somewhere else", () => {
    // A request queued behind a long turn is a minutes-old intent by the time
    // the field comes back; honouring it would yank focus off whatever the
    // reader picked up in the meantime.
    const { rerender } = render(
      <ChatComposer
        {...baseProps}
        active
        draftKey="conv:one"
        focusRequest={1}
      />,
    );
    rerender(
      <ChatComposer
        {...baseProps}
        active
        draftKey="conv:two"
        focusRequest={2}
      />,
    );

    const accountMenu = document.createElement("button");
    document.body.append(accountMenu);
    accountMenu.focus();
    accountMenu.dispatchEvent(new Event("pointerdown", { bubbles: true }));

    rerender(
      <ChatComposer {...baseProps} draftKey="conv:two" focusRequest={2} />,
    );

    expect(accountMenu).toHaveFocus();
    expect(screen.getByRole("textbox")).not.toHaveFocus();
    accountMenu.remove();
  });

  it("watches from the send, not from the turn going active", () => {
    // A first send waits on conversation creation and cache projection before
    // the transport says `running`, so `sending && !active` can last seconds.
    // Movement inside that window counts.
    const { rerender } = render(
      <ChatComposer {...baseProps} draftKey="conv:one" />,
    );
    expect(screen.getByRole("textbox")).toHaveFocus();

    rerender(<ChatComposer {...baseProps} sending draftKey="conv:one" />);
    document.body.dispatchEvent(new Event("wheel", { bubbles: true }));

    rerender(
      <ChatComposer {...baseProps} sending active draftKey="conv:one" />,
    );
    dropFocusToBody();
    rerender(<ChatComposer {...baseProps} active draftKey="conv:one" />);
    rerender(<ChatComposer {...baseProps} draftKey="conv:one" />);

    expect(screen.getByRole("textbox")).not.toHaveFocus();
  });

  it("does not let one turn's verdict veto an unrelated later focus", () => {
    // The reader moves on mid-turn and the turn ends with focus still on the
    // control they moved to, so nothing consumes the verdict. It must not
    // survive to suppress the next parked draft-key move.
    const { rerender } = render(
      <ChatComposer {...baseProps} draftKey="conv:one" />,
    );
    rerender(<ChatComposer {...baseProps} active draftKey="conv:one" />);
    const menu = document.createElement("button");
    document.body.append(menu);
    menu.focus();
    menu.dispatchEvent(new Event("pointerdown", { bubbles: true }));

    rerender(<ChatComposer {...baseProps} draftKey="conv:one" />);
    expect(menu).toHaveFocus();

    // Later: the menu closes, then browser Back moves to another chat.
    menu.remove();
    rerender(<ChatComposer {...baseProps} draftKey="conv:two" />);

    expect(screen.getByRole("textbox")).toHaveFocus();
  });

  it("does not count typing in the composer itself as moving on", () => {
    const { rerender } = render(
      <ChatComposer {...baseProps} draftKey="conv:one" />,
    );
    const textarea = screen.getByRole("textbox");

    rerender(<ChatComposer {...baseProps} active draftKey="conv:one" />);
    textarea.dispatchEvent(new Event("keydown", { bubbles: true }));
    dropFocusToBody();

    rerender(<ChatComposer {...baseProps} draftKey="conv:one" />);

    expect(screen.getByRole("textbox")).toHaveFocus();
  });

  it("takes focus back when the turn that disabled it ends", () => {
    // A disabled textarea drops focus to the body; without this the reader has
    // to click back into the composer after every single answer.
    const { rerender } = render(
      <ChatComposer {...baseProps} draftKey="conv:one" />,
    );
    expect(screen.getByRole("textbox")).toHaveFocus();

    rerender(<ChatComposer {...baseProps} active draftKey="conv:one" />);
    // jsdom does not drop focus when an element is disabled; browsers do.
    dropFocusToBody();
    expect(screen.getByRole("textbox")).not.toHaveFocus();

    rerender(<ChatComposer {...baseProps} draftKey="conv:one" />);

    expect(screen.getByRole("textbox")).toHaveFocus();
  });

  it("does not grab focus from a reader who was not in the composer", () => {
    // The turn took nothing from them, so it has nothing to give back — a
    // reader scrolling the transcript stays where they are.
    const { rerender } = render(
      <ChatComposer {...baseProps} draftKey="conv:one" />,
    );
    dropFocusToBody();
    expect(screen.getByRole("textbox")).not.toHaveFocus();

    rerender(<ChatComposer {...baseProps} active draftKey="conv:one" />);
    rerender(<ChatComposer {...baseProps} draftKey="conv:one" />);

    expect(screen.getByRole("textbox")).not.toHaveFocus();
  });

  it("leaves focus alone when a turn ends under someone's hands", () => {
    // Turns finish on their own schedule — often while the reader is part-way
    // through an approval card. Yanking focus out of that is worse than the
    // click it saves.
    const { rerender } = render(
      <ChatComposer {...baseProps} draftKey="conv:one" />,
    );
    expect(screen.getByRole("textbox")).toHaveFocus();

    rerender(<ChatComposer {...baseProps} active draftKey="conv:one" />);
    const approve = document.createElement("button");
    document.body.append(approve);
    approve.focus();

    rerender(<ChatComposer {...baseProps} draftKey="conv:one" />);

    expect(approve).toHaveFocus();
    expect(screen.getByRole("textbox")).not.toHaveFocus();
    approve.remove();
  });

  it("does not raise the on-screen keyboard on a touch device", () => {
    vi.stubGlobal(
      "matchMedia",
      vi.fn((query: string) => ({
        matches: query === "(pointer: coarse)",
        media: query,
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      })),
    );

    render(<ChatComposer {...baseProps} draftKey="conv:one" />);

    expect(screen.getByRole("textbox")).not.toHaveFocus();
  });
});

let resizeCallbacks: ResizeObserverCallback[];

class ResizeObserverMock {
  constructor(callback: ResizeObserverCallback) {
    resizeCallbacks.push(callback);
  }

  observe() {}

  disconnect() {}
}

function renderMeasuredComposer() {
  render(
    <ChatComposer
      active={false}
      sending={false}
      ownerUserId="user-1"
      draftKey="conv:layout"
      onSend={vi.fn().mockResolvedValue(undefined)}
      onStop={vi.fn().mockResolvedValue(undefined)}
    />,
  );

  const textarea = screen.getByRole("textbox");
  fireEvent.change(textarea, { target: { value: "Draft" } });
  const button = screen.getByRole("button", { name: "Send message" });
  const controls = button.parentElement;
  const composer = textarea.closest<HTMLElement>("[data-composer-editor]");
  const textMeasure = composer?.querySelector(":scope > span[aria-hidden]");
  if (!controls || !composer || !(textMeasure instanceof HTMLElement)) {
    throw new Error("Composer measurement elements were not rendered");
  }

  return { button, composer, controls, textarea, textMeasure };
}

function setComposerMetrics({
  composer,
  controls,
  textMeasure,
  composerWidth = 400,
  controlsWidth = 32,
  textWidth,
}: {
  composer: HTMLElement;
  controls: HTMLElement;
  textMeasure: HTMLElement;
  composerWidth?: number;
  controlsWidth?: number;
  textWidth: number;
}) {
  composer.style.padding = "6px";
  composer.style.gap = "6px";
  Object.defineProperty(composer, "clientWidth", {
    configurable: true,
    value: composerWidth,
  });
  vi.spyOn(controls, "getBoundingClientRect").mockReturnValue({
    ...controls.getBoundingClientRect(),
    width: controlsWidth,
  });
  vi.spyOn(textMeasure, "getBoundingClientRect").mockReturnValue({
    ...textMeasure.getBoundingClientRect(),
    width: textWidth,
  });
}

describe("ChatComposer measured layout", () => {
  beforeEach(() => {
    localStorage.clear();
    useAssistantDraftStore.setState({ ownerUserId: null, drafts: {} });
    resizeCallbacks = [];
    vi.stubGlobal("ResizeObserver", ResizeObserverMock);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("uses a centered row without the broker caption", () => {
    const { button, composer, textarea } = renderMeasuredComposer();

    expect(
      screen.queryByText(
        "Every agent action is brokered, scoped, and audit-logged by NyxID.",
      ),
    ).not.toBeInTheDocument();
    expect(composer).toHaveClass("flex", "items-center");
    expect(button).toHaveClass("h-8");
    expect(textarea).toHaveClass("min-h-8", "px-0");
  });

  it("keeps a short single-line draft and its action inline", () => {
    const parts = renderMeasuredComposer();
    setComposerMetrics({ ...parts, textWidth: 120 });

    fireEvent.change(parts.textarea, { target: { value: "Short draft" } });

    expect(parts.composer).toHaveClass("items-center");
    expect(parts.composer).not.toHaveClass("flex-col");
    expect(parts.controls).not.toHaveClass("self-end");
  });

  it("moves the action below when text exceeds the remaining inline width", () => {
    const parts = renderMeasuredComposer();
    setComposerMetrics({ ...parts, textWidth: 370 });

    fireEvent.change(parts.textarea, {
      target: { value: "Draft reaching the remaining-width threshold" },
    });

    expect(parts.composer).toHaveClass("flex-col", "items-stretch");
    expect(parts.controls).toHaveClass("items-center");
    expect(parts.controls).not.toHaveClass("self-end");
  });

  it("returns inline when text falls below the threshold", () => {
    const parts = renderMeasuredComposer();
    let textWidth = 370;
    setComposerMetrics({ ...parts, textWidth });
    vi.mocked(parts.textMeasure.getBoundingClientRect).mockImplementation(
      () => ({ width: textWidth }) as DOMRect,
    );

    fireEvent.change(parts.textarea, { target: { value: "Long draft" } });
    expect(parts.composer).toHaveClass("flex-col");

    textWidth = 80;
    fireEvent.change(parts.textarea, { target: { value: "Short" } });
    expect(parts.composer).not.toHaveClass("flex-col");
    expect(parts.composer).toHaveClass("items-center");
  });

  it("uses multiline layout immediately for an explicit newline", () => {
    const parts = renderMeasuredComposer();
    setComposerMetrics({ ...parts, textWidth: 40 });

    fireEvent.change(parts.textarea, {
      target: { value: "Line one\nLine two" },
    });

    expect(parts.composer).toHaveClass("flex-col", "items-stretch");
  });

  it("recalculates remaining text width when controls grow", async () => {
    const parts = renderMeasuredComposer();
    let controlsWidth = 32;
    setComposerMetrics({ ...parts, controlsWidth, textWidth: 310 });
    vi.mocked(parts.controls.getBoundingClientRect).mockImplementation(
      () => ({ width: controlsWidth }) as DOMRect,
    );

    fireEvent.change(parts.textarea, { target: { value: "Draft" } });
    expect(parts.composer).not.toHaveClass("flex-col");

    controlsWidth = 80;
    act(() => {
      for (const callback of resizeCallbacks) {
        callback([], {} as ResizeObserver);
      }
    });
    await waitFor(() => expect(parts.composer).toHaveClass("flex-col"));
  });

  it("caps long drafts and fades only scrollable textarea edges", () => {
    const { textarea } = renderMeasuredComposer();
    textarea.style.lineHeight = "20px";
    textarea.style.paddingTop = "4px";
    textarea.style.paddingBottom = "4px";
    Object.defineProperties(textarea, {
      clientHeight: { configurable: true, value: 88 },
      scrollHeight: { configurable: true, value: 260 },
      scrollTop: { configurable: true, writable: true, value: 0 },
    });

    fireEvent.change(textarea, { target: { value: "A long draft" } });
    expect(textarea).toHaveStyle({ height: "92px", overflowY: "scroll" });

    const fades = textarea.parentElement?.querySelectorAll(
      ':scope > [aria-hidden="true"]:not([data-composer-scrollbar])',
    );
    expect(fades).toBeDefined();
    if (!fades) return;
    expect(fades).toHaveLength(2);
    expect(fades[0]).toHaveClass("opacity-0");
    expect(fades[1]).toHaveClass("opacity-100");

    textarea.scrollTop = 40;
    fireEvent.scroll(textarea);
    expect(fades[0]).toHaveClass("opacity-100");
    expect(fades[1]).toHaveClass("opacity-100");
  });
});

describe("ChatComposer @mentions (group chats)", () => {
  const mentions = [
    { id: "a1", name: "NyxBot", kind: "nyxbot" as const },
    { id: "a2", name: "researcher", kind: "specialist" as const },
    { id: "a3", name: "release-notes", kind: "specialist" as const },
  ];

  beforeEach(() => {
    localStorage.clear();
    useAssistantDraftStore.setState({ ownerUserId: null, drafts: {} });
    baseProps.onSend.mockClear();
  });

  function type(input: HTMLTextAreaElement, value: string) {
    fireEvent.change(input, { target: { value, selectionStart: value.length } });
    input.setSelectionRange(value.length, value.length);
    fireEvent.select(input);
  }

  function renderMentions() {
    render(
      <ChatComposer
        {...baseProps}
        draftKey="group:one"
        placeholder="Message the group — @mention an agent"
        mentions={mentions}
      />,
    );
    return screen.getByRole("combobox", { name: "Message the group — @mention an agent" }) as HTMLTextAreaElement;
  }

  it("uses the given placeholder", () => {
    render(<ChatComposer {...baseProps} draftKey="conv:one" placeholder="Message NyxBot" />);
    expect(screen.getByRole("textbox")).toHaveAttribute("placeholder", "Message NyxBot");
  });

  it("labels a shared agent and inserts its exact collision-safe handle", async () => {
    const id = "12345678-1234-4123-8123-1234567890ab";
    render(<ChatComposer {...baseProps} draftKey="shared-crew" mentions={[{ id, name: id, display_name: "researcher", kind: "specialist", shared: true, owner_name: "Publisher" }]} />);
    const input = screen.getByRole("combobox") as HTMLTextAreaElement;
    type(input, "@researcher");
    expect(screen.getByRole("option")).toHaveTextContent("Shared agent · Publisher");
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
    expect(input).toHaveValue(`@${id} `);
  });

  it("offers people alongside agents and inserts the exact person handle", async () => {
    render(<ChatComposer {...baseProps} draftKey="people-mentions" mentions={[
      { id: "person", name: "person-0123456789abcdef", display_name: "Shining", kind: "person" },
      { id: "agent", name: "office", display_name: "Office Agent", kind: "specialist" },
    ]} />);
    const input = screen.getByRole("combobox") as HTMLTextAreaElement;
    type(input, "@");
    expect(screen.getAllByRole("option")).toHaveLength(2);
    expect(screen.getByRole("option", { name: /Shining/ })).toHaveTextContent("Person");
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
    expect(input).toHaveValue("@person-0123456789abcdef ");
  });

  it("lists matching members after @ and inserts the chosen one with Enter", async () => {
    const input = renderMentions();
    expect(input).toHaveAttribute("aria-expanded", "false");
    type(input, "hey @re");
    const list = screen.getByRole("listbox", { name: "Mention an agent" });
    expect(input).toHaveAttribute("aria-expanded", "true");
    const options = screen.getAllByRole("option");
    expect(options.map((option) => option.textContent)).toEqual([
      expect.stringContaining("researcher"),
      expect.stringContaining("release-notes"),
    ]);
    expect(options[0]).toHaveAttribute("aria-selected", "true");
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(screen.getAllByRole("option")[1]).toHaveAttribute("aria-selected", "true");
    expect(input).toHaveAttribute("aria-activedescendant", screen.getAllByRole("option")[1]!.id);
    await act(async () => {
      fireEvent.keyDown(input, { key: "Enter" });
    });
    // Enter chose a member instead of sending.
    expect(baseProps.onSend).not.toHaveBeenCalled();
    expect(input).toHaveValue("hey @release-notes ");
    expect(list).not.toBeInTheDocument();
  });

  it("inserts with Tab or a click, and Escape dismisses the list", async () => {
    const input = renderMentions();
    type(input, "@nyx");
    await act(async () => {
      fireEvent.keyDown(input, { key: "Tab" });
    });
    expect(input).toHaveValue("@NyxBot ");
    type(input, "@NyxBot and @res");
    fireEvent.click(screen.getByRole("option", { name: /researcher/ }));
    expect(input).toHaveValue("@NyxBot and @researcher ");
    type(input, "@NyxBot and @researcher @");
    expect(screen.getByRole("listbox")).toBeInTheDocument();
    fireEvent.keyDown(input, { key: "Escape" });
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
  });

  it("sends with Enter when no member matches", async () => {
    const input = renderMentions();
    type(input, "@stranger hello");
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
    await act(async () => {
      fireEvent.keyDown(input, { key: "Enter" });
    });
    expect(baseProps.onSend).toHaveBeenCalledWith("@stranger hello");
  });
});

it("replaces voice with Send for a draft and retains the active call control beside Stop when empty", () => {
  useAssistantDraftStore.setState({ ownerUserId: null, drafts: {} });
  const onVoice = vi.fn();
  const { rerender } = render(
    <ChatComposer {...baseProps} draftKey={null} onVoice={onVoice} />,
  );
  expect(
    screen.queryByRole("button", { name: "Send message" }),
  ).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Open voice call" }));
  expect(onVoice).toHaveBeenCalledTimes(1);
  fireEvent.change(screen.getByRole("textbox"), {
    target: { value: "An unsent draft" },
  });
  expect(screen.queryByRole("button", { name: "Open voice call" })).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Send message" })).toBeEnabled();
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "" } });
  rerender(
    <ChatComposer
      {...baseProps}
      draftKey={null}
      onVoice={onVoice}
      uploadBlocked
    />,
  );
  expect(
    screen.queryByRole("button", { name: "Open voice call" }),
  ).not.toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: "Send message" }),
  ).not.toBeInTheDocument();
  rerender(
    <ChatComposer
      {...baseProps}
      draftKey={null}
      onVoice={onVoice}
      hasAttachments
    />,
  );
  expect(screen.getByRole("button", { name: "Send message" })).toBeEnabled();
  expect(screen.queryByRole("button", { name: "Open voice call" })).not.toBeInTheDocument();
  rerender(
    <ChatComposer
      {...baseProps}
      draftKey={null}
      onVoice={onVoice}
      active
      voiceActive
    />,
  );
  expect(
    screen.getByRole("button", { name: "Stop assistant turn" }),
  ).toBeEnabled();
  expect(
    screen.getByRole("button", { name: "Open voice call" }),
  ).toHaveAttribute("aria-pressed", "true");
});
