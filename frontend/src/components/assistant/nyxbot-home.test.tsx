import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useState, type ComponentProps } from "react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";
import { useAuthStore } from "@/stores/auth-store";
import { AwayList, NyxBotHome } from "./nyxbot-home";

afterEach(() => {
  cleanup();
  useAuthStore.setState({ user: null });
});

const at = (minute: number) => `2026-09-29T10:${String(minute).padStart(2, "0")}:00Z`;

function specialist(index: number): AssistantAgent {
  return {
    id: `agent-${index}`,
    kind: "specialist",
    name: `agent-${index}`,
    description: "",
    display_name: null,
    persona: null,
    specialty: null,
    created_by: "user",
    status: "idle",
    services: [],
    account_read: false,
    guest_access: {},
    pending_requests: [],
    last_reply: { seq: 1, status: "completed", text: `reply ${index}`, created_at: at(index) },
    home_conversation_id: null,
    memory_count: 0,
    created_at: at(0),
    last_active_at: at(index),
    destroyed_at: null,
    pending_acknowledgements: 0,
    channels: [],
  };
}

it("shows the newest six and reveals the rest six at a time", async () => {
  const agents = Array.from({ length: 14 }, (_, index) => specialist(index + 1));
  render(<AwayList agents={agents} onOpenAgent={vi.fn()} onOpenConversation={vi.fn()} />);
  expect(screen.getAllByRole("listitem")).toHaveLength(6);
  expect(screen.getByText("reply 14")).toBeInTheDocument();
  expect(screen.queryByText("reply 8")).not.toBeInTheDocument();

  await userEvent.click(screen.getByRole("button", { name: "and 8 more" }));
  expect(screen.getAllByRole("listitem")).toHaveLength(12);
  await userEvent.click(screen.getByRole("button", { name: "and 2 more" }));
  expect(screen.getAllByRole("listitem")).toHaveLength(14);
  expect(screen.getByText("reply 1")).toBeInTheDocument();

  await userEvent.click(screen.getByRole("button", { name: "Show less" }));
  expect(screen.getAllByRole("listitem")).toHaveLength(6);
});

it("offers no toggle when everything fits", () => {
  render(<AwayList agents={[specialist(1), specialist(2)]} onOpenAgent={vi.fn()} onOpenConversation={vi.fn()} />);
  expect(screen.getAllByRole("listitem")).toHaveLength(2);
  expect(screen.queryByRole("button", { name: /^Show/ })).not.toBeInTheDocument();
});

type HomeProps = ComponentProps<typeof NyxBotHome>;
const suggestion = { id: "research", title: "Research a topic", description: "Choose something to learn", prompt: "Research", icon: "search" };

function home(props: Partial<HomeProps> = {}) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const base: HomeProps = {
    userName: "Reader", agents: [], agentsLoading: false, bottomInset: 0,
    onChat: vi.fn(), onOpenConversation: vi.fn(), nextSteps: [suggestion], onStartNextStep: vi.fn(),
    onHideNextSteps: vi.fn(), onShowNextSteps: vi.fn(), ...props,
  };
  function Harness() {
    const [hidden, setHidden] = useState(base.suggestionsHidden ?? false);
    return <NyxBotHome {...base} suggestionsHidden={hidden}
      onHideNextSteps={() => { base.onHideNextSteps?.(); setHidden(true); }}
      onShowNextSteps={() => { base.onShowNextSteps?.(); setHidden(false); }} />;
  }
  const wrapper = ({ children }: { children: React.ReactNode }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>;
  return { base, wrapper, ...render(<Harness />, { wrapper }) };
}

function pendingHome(initialHidden: boolean) {
  const { base, rerender } = home();
  function PendingHome({ settled = false, failed = false, serverHidden }: { settled?: boolean; failed?: boolean; serverHidden?: boolean }) {
    const [requestedHidden, setRequestedHidden] = useState<boolean>();
    return <NyxBotHome {...base}
      suggestionsHidden={serverHidden ?? (failed ? initialHidden : requestedHidden ?? initialHidden)}
      suggestionsPending={requestedHidden !== undefined && !settled}
      suggestionsError={failed ? initialHidden ? "show" : "hide" : undefined}
      onHideNextSteps={() => { base.onHideNextSteps?.(); setRequestedHidden(true); }}
      onShowNextSteps={() => { base.onShowNextSteps?.(); setRequestedHidden(false); }} />;
  }
  rerender(<PendingHome />);
  return {
    base,
    settle: (failed = false) => rerender(<PendingHome settled failed={failed} />),
    refetch: (hidden: boolean, failed = true) => rerender(<PendingHome settled failed={failed} serverHidden={hidden} />),
  };
}

async function repeatPendingActivation(button: HTMLElement) {
  const user = userEvent.setup();
  button.focus();
  expect(button).toHaveAttribute("aria-disabled", "true");
  expect(button).not.toBeDisabled();
  for (let repeat = 0; repeat < 2; repeat++) {
    await user.click(button);
    expect(button).toHaveFocus();
    expect(document.activeElement).not.toBe(document.body);
    await user.keyboard("{Enter}");
    expect(button).toHaveFocus();
    expect(document.activeElement).not.toBe(document.body);
    await user.keyboard(" ");
    expect(button).toHaveFocus();
    expect(document.activeElement).not.toBe(document.body);
  }
}

it("offers Show suggestions when Home loads with hidden recommendations", async () => {
  const { base } = home({ suggestionsHidden: true });
  expect(screen.getByText("Suggestions are hidden.")).toBeVisible();
  expect(screen.queryByText("Research a topic")).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Show suggestions" }));
  expect(base.onShowNextSteps).toHaveBeenCalledOnce();
  expect(screen.getByText("Research a topic")).toBeVisible();
  expect(screen.getByRole("status")).toHaveTextContent("Suggestions shown.");
});

it.each([false, true])("does not announce initial suggestion visibility (hidden: %s)", (hidden) => {
  home({ suggestionsHidden: hidden });
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
});

it.each([false, true])("transfers focused visibility controls without scrolling on a background flip (initially hidden: %s)", (hidden) => {
  const { base, rerender } = home();
  rerender(<NyxBotHome {...base} suggestionsHidden={hidden} />);
  screen.getByRole("button", { name: hidden ? "Show suggestions" : "Hide" }).focus();
  const focus = vi.spyOn(HTMLElement.prototype, "focus");
  try {
    rerender(<NyxBotHome {...base} suggestionsHidden={!hidden} />);
    expect(screen.getByRole("button", { name: hidden ? "Hide" : "Show suggestions" })).toHaveFocus();
    expect(document.activeElement).not.toBe(document.body);
    expect(focus).toHaveBeenCalledExactlyOnceWith({ preventScroll: true });
    expect(screen.getByRole("status")).toBeEmptyDOMElement();
    expect(base.onHideNextSteps).not.toHaveBeenCalled();
    expect(base.onShowNextSteps).not.toHaveBeenCalled();
  } finally {
    focus.mockRestore();
  }
});

it("leaves focus elsewhere and forgets a visibility control after focus moves away", () => {
  const { base, rerender } = home();
  rerender(<NyxBotHome {...base} suggestionsHidden />);
  screen.getByRole("button", { name: "Show suggestions" }).focus();
  const elsewhere = screen.getByRole("link", { name: "All" });
  elsewhere.focus();
  rerender(<NyxBotHome {...base} suggestionsHidden={false} />);
  expect(elsewhere).toHaveFocus();
  elsewhere.blur();
  expect(document.activeElement).toBe(document.body);
  rerender(<NyxBotHome {...base} suggestionsHidden />);
  expect(document.activeElement).toBe(document.body);
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
});

it.each([false, true])("clears stale success announcements without announcing background flips (initially hidden: %s)", async (hidden) => {
  const { base, rerender } = home();
  rerender(<NyxBotHome {...base} suggestionsHidden={hidden} />);
  await userEvent.click(screen.getByRole("button", { name: hidden ? "Show suggestions" : "Hide" }));
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
  rerender(<NyxBotHome {...base} suggestionsHidden={!hidden} />);
  const announcement = hidden ? "Suggestions shown." : "Suggestions hidden.";
  expect(screen.getByRole("status")).toHaveTextContent(announcement);
  expect(screen.getByRole("button", { name: hidden ? "Hide" : "Undo" })).toHaveFocus();
  rerender(<NyxBotHome {...base} suggestionsHidden={hidden} />);
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
  expect(screen.getByRole("button", { name: hidden ? "Show suggestions" : "Hide" })).toHaveFocus();
  expect(document.activeElement).not.toBe(document.body);
  rerender(<NyxBotHome {...base} suggestionsHidden={!hidden} />);
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
  expect(hidden ? base.onShowNextSteps : base.onHideNextSteps).toHaveBeenCalledOnce();
  expect(hidden ? base.onHideNextSteps : base.onShowNextSteps).not.toHaveBeenCalled();
});

it("replaces Hide with a focused Undo, announces the change and restores with the keyboard", async () => {
  const user = userEvent.setup();
  const { base } = home();
  const hide = screen.getByRole("button", { name: "Hide" });
  hide.focus();
  await user.keyboard("{Enter}");
  const undo = screen.getByRole("button", { name: "Undo" });
  await waitFor(() => expect(undo).toHaveFocus());
  expect(screen.getByRole("status")).toHaveTextContent("Suggestions hidden.");
  expect(screen.getByRole("status")).toHaveAttribute("aria-live", "polite");
  await user.keyboard("{Enter}");
  expect(base.onShowNextSteps).toHaveBeenCalledOnce();
  expect(screen.getByText("Research a topic")).toBeVisible();
  expect(screen.getByRole("status")).toHaveTextContent("Suggestions shown.");
  await waitFor(() => expect(screen.getByRole("button", { name: "Hide" })).toHaveFocus());
});

it.each([
  { name: "Hide", hidden: false },
  { name: "Show suggestions", hidden: true },
  { name: "Retry", hidden: false, error: "hide" as const },
  { name: "Retry", hidden: true, error: "show" as const },
])("ignores pending click, Enter and Space on $name (error: $error)", async ({ name, hidden, error }) => {
  const { base } = home({ suggestionsHidden: hidden, suggestionsPending: true, suggestionsError: error });
  await repeatPendingActivation(screen.getByRole("button", { name }));
  expect(base.onHideNextSteps).not.toHaveBeenCalled();
  expect(base.onShowNextSteps).not.toHaveBeenCalled();
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
  expect(screen.getByRole("button", { name: hidden ? "Show suggestions" : "Hide" })).toBeVisible();
});

it.each([false, true])("keeps the counterpart focused throughout a pending request (initially hidden: %s)", async (hidden) => {
  const user = userEvent.setup();
  const { base, settle } = pendingHome(hidden);
  screen.getByRole("button", { name: hidden ? "Show suggestions" : "Hide" }).focus();
  await user.keyboard("{Enter}");
  const counterpart = screen.getByRole("button", { name: hidden ? "Hide" : "Undo" });
  expect(counterpart).toHaveFocus();
  expect(document.activeElement).not.toBe(document.body);
  await repeatPendingActivation(counterpart);
  expect(hidden ? base.onShowNextSteps : base.onHideNextSteps).toHaveBeenCalledOnce();
  expect(hidden ? base.onHideNextSteps : base.onShowNextSteps).not.toHaveBeenCalled();
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
  settle();
  expect(counterpart).toHaveFocus();
  expect(document.activeElement).not.toBe(document.body);
  expect(counterpart).toHaveAttribute("aria-disabled", "false");
  expect(screen.getByRole("status")).toHaveTextContent(hidden ? "Suggestions shown." : "Suggestions hidden.");
});

it.each([false, true])("preserves focus moved elsewhere while a suggestion request settles (failed: %s)", async (failed) => {
  const { settle } = pendingHome(false);
  await userEvent.click(screen.getByRole("button", { name: "Hide" }));
  expect(screen.getByRole("button", { name: "Undo" })).toHaveFocus();
  const elsewhere = screen.getByRole("link", { name: "All" });
  elsewhere.focus();
  settle(failed);
  expect(elsewhere).toHaveFocus();
});

it.each([false, true])("returns focus to the original control after rollback (initially hidden: %s)", async (hidden) => {
  const user = userEvent.setup();
  const { base, settle } = pendingHome(hidden);
  screen.getByRole("button", { name: hidden ? "Show suggestions" : "Hide" }).focus();
  await user.keyboard("{Enter}");
  const counterpart = screen.getByRole("button", { name: hidden ? "Hide" : "Undo" });
  expect(counterpart).toHaveFocus();
  expect(document.activeElement).not.toBe(document.body);
  await repeatPendingActivation(counterpart);
  settle(true);
  const original = screen.getByRole("button", { name: hidden ? "Show suggestions" : "Hide" });
  expect(original).toHaveFocus();
  expect(document.activeElement).not.toBe(document.body);
  expect(original).toHaveAttribute("aria-disabled", "false");
  expect(screen.getByRole("button", { name: "Retry" })).toBeVisible();
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
  expect(hidden ? base.onShowNextSteps : base.onHideNextSteps).toHaveBeenCalledOnce();
  expect(hidden ? base.onHideNextSteps : base.onShowNextSteps).not.toHaveBeenCalled();
});

it.each([false, true])("keeps focus through rollback followed by a server refetch flip (initially hidden: %s)", async (hidden) => {
  const { base, settle, refetch } = pendingHome(hidden);
  await userEvent.click(screen.getByRole("button", { name: hidden ? "Show suggestions" : "Hide" }));
  settle(true);
  expect(screen.getByRole("button", { name: hidden ? "Show suggestions" : "Hide" })).toHaveFocus();
  refetch(!hidden);
  expect(screen.getByRole("button", { name: hidden ? "Hide" : "Undo" })).toHaveFocus();
  expect(document.activeElement).not.toBe(document.body);
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
  refetch(!hidden, false);
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
  expect(hidden ? base.onShowNextSteps : base.onHideNextSteps).toHaveBeenCalledOnce();
  expect(hidden ? base.onHideNextSteps : base.onShowNextSteps).not.toHaveBeenCalled();
});

it("announces a restore only after the request succeeds", async () => {
  const { base, rerender } = home();
  function PendingRestore({ pending }: { pending: boolean }) {
    const [hidden, setHidden] = useState(true);
    return <NyxBotHome {...base} suggestionsHidden={hidden} suggestionsPending={!hidden && pending}
      onShowNextSteps={() => setHidden(false)} />;
  }
  rerender(<PendingRestore pending />);
  await userEvent.click(screen.getByRole("button", { name: "Show suggestions" }));
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
  rerender(<PendingRestore pending={false} />);
  await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Suggestions shown."));
});

it.each(["hide", "show"] as const)("shows a localized retry action after %s fails", async (operation) => {
  const { base } = home({ suggestionsHidden: operation === "show", suggestionsError: operation });
  expect(screen.getByRole("alert")).toHaveTextContent(`Couldn't ${operation} suggestions. Try again.`);
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(operation === "hide" ? base.onHideNextSteps : base.onShowNextSteps).toHaveBeenCalledOnce();
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
});

it("has no restore row without recommendations", () => {
  home({ suggestionsHidden: true, nextSteps: [] });
  expect(screen.queryByRole("button", { name: "Show suggestions" })).not.toBeInTheDocument();
  expect(screen.queryByText("Suggestions are hidden.")).not.toBeInTheDocument();
});

it("keeps the greeting's face at rest while agents work", () => {
  useAuthStore.setState({ user: { capabilities: { enabled_features: ["assistant:avatars"] } } as never });
  const personal = { ...specialist(1), kind: "nyxbot" as const, name: "NyxBot", activity: [
    { conversation_id: "a", state: "waiting" as const },
  ] };
  const working = { ...specialist(2), status: "running" as const, activity: [
    { conversation_id: "b", state: "working" as const },
  ] };
  const { container } = render(
    <QueryClientProvider client={new QueryClient()}>
      <NyxBotHome userName="Reader" agents={[personal, working]} agentsLoading={false}
        bottomInset={0} onChat={vi.fn()} onOpenConversation={vi.fn()} />
    </QueryClientProvider>,
  );
  expect(container.querySelector('header [data-avatar-activity]')).not.toBeInTheDocument();
  expect(container.querySelector('header [data-avatar-state="idle"]')).toBeInTheDocument();
});

it.each([
  ["zh-CN", "来看看已经完成的工作。"],
  ["zh-TW", "來看看已經完成的工作。"],
])("renders the whole greeting and its emphasis in %s", async (language, sentence) => {
  const { appI18n } = await import("@/i18n");
  await appI18n.changeLanguage(language);
  const view = home();
  try {
    const heading = screen.getByRole("heading", { level: 1 });
    expect(heading.textContent).toContain(`，Reader。${sentence}`);
    expect(heading.querySelector("em")).toHaveTextContent("完成");
  } finally {
    view.unmount();
    await appI18n.changeLanguage("en");
  }
});

it("keeps to the chat: no roster, crews, memory or approvals section", () => {
  const { container } = home({ agents: [{ ...specialist(5), kind: "nyxbot", name: "NyxBot" }, specialist(2)] });
  expect(screen.getAllByRole("heading", { level: 2 }).map((heading) => heading.textContent)).toEqual(["While you were away", "What's next"]);
  expect(container.querySelector("aside")).toBeNull();
  for (const name of [/crew/i, /create new agent/i, /manage/i]) expect(screen.queryByRole("button", { name })).not.toBeInTheDocument();
});

it("keeps a waiting request in reach, before the replies", async () => {
  const asking = { ...specialist(1), pending_requests: [{ id: "ask-1", kind: "confirmation", summary: "Send the invoice",
    conversation_id: "nyxa-ask", created_at: at(1), expires_at: null }] } as unknown as AssistantAgent;
  const { base } = home({ agents: [specialist(9), asking] });
  const away = within(screen.getByRole("region", { name: "While you were away" }));
  const rows = away.getAllByRole("listitem");
  expect(rows[0]).toHaveTextContent("Send the invoice");
  expect(rows[0]).toHaveTextContent("Needs a decision");
  await userEvent.click(within(rows[0]!).getByRole("button"));
  expect(base.onOpenConversation).toHaveBeenCalledWith("nyxa-ask");
});

it("puts one inert dither behind the greeting", () => {
  const { container } = home();
  const art = container.querySelector("header canvas[data-home-dither]")!;
  expect(art).toHaveAttribute("aria-hidden", "true");
  expect(art).toHaveClass("pointer-events-none", "-z-10", "forced-colors:hidden");
  expect(container.querySelectorAll("canvas[data-home-dither]")).toHaveLength(1);
});

it.each([
  // Room beside the greeting: the picture ends 24px before the widest line.
  { layout: "wide", header: 1086, greeting: 668, date: 230, margin: 0, right: 1086 - 668 - 24, bottom: 150, outside: 0 },
  // The default column leaves too little, so the page's empty margin helps.
  { layout: "margin", header: 758, greeting: 600, date: 230, margin: 160, right: 758 - 600 - 24 + 160, bottom: 150, outside: 160 },
  // None: it moves up beside the date, above the greeting.
  { layout: "narrow", header: 358, greeting: 358, date: 235, margin: 0, right: 358 - 235 - 24, bottom: 20, outside: 0 },
])("fits the dither in the space the text leaves free, faded at every edge ($layout)", ({ header, greeting, date, margin, right, bottom, outside }) => {
  const cells: [number, number][] = [];
  const measure = (name: "clientWidth" | "clientHeight" | "offsetWidth" | "offsetHeight" | "offsetTop", value: (tag: string) => number) =>
    vi.spyOn(HTMLElement.prototype, name, "get").mockImplementation(function (this: HTMLElement) { return value(this.tagName); });
  const spies = [
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({ clearRect: vi.fn(), fillRect: (x: number, y: number) => cells.push([x, y]) } as never),
    // The scroller is wider than the column by a margin on each side.
    vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockImplementation(function (this: HTMLElement) {
      return this.matches("[data-chat-transcript]") ? header + 2 * margin : header;
    }),
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      return this.matches("[data-chat-transcript]") ? new DOMRect(0, 0, header + 2 * margin, 600) : new DOMRect(margin, 0, header, 150);
    }),
    measure("clientHeight", () => 150),
    measure("offsetWidth", (tag) => (tag === "H1" ? greeting : tag === "P" ? 300 : date)),
    measure("offsetHeight", () => 20),
    measure("offsetTop", (tag) => (tag === "CANVAS" ? -34 : 0)),
  ];
  try {
    const { container } = home();
    const { width, height, style } = container.querySelector<HTMLCanvasElement>("canvas[data-home-dither]")!;
    expect(parseFloat(style.right)).toBe(outside ? -outside : 0);
    expect(width * 3).toBeLessThanOrEqual(right);
    expect(height * 3).toBeLessThanOrEqual(bottom + 34);
    expect(cells.length).toBeGreaterThan(20);
    expect(cells.filter(([x, y]) => x === 0 || y === 0 || x === width - 1 || y === height - 1)).toEqual([]);
  } finally {
    for (const spy of spies) spy.mockRestore();
  }
});

describe("the dither's motion", () => {
  /** Runs `frames` animation frames, 100ms apart, and counts how often the picture is redrawn. */
  function redraws(frames: number) {
    let pending: FrameRequestCallback | undefined;
    let now = performance.now();
    const clearRect = vi.fn();
    const spies = [
      vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({ clearRect, fillRect: vi.fn() } as never),
      vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => { pending = callback; return 1; }),
    ];
    try {
      home();
      clearRect.mockClear();
      for (let frame = 0; frame < frames; frame++) {
        const run = pending;
        pending = undefined;
        now += 100;
        run?.(now);
      }
      return clearRect.mock.calls.length;
    } finally {
      for (const spy of spies) spy.mockRestore();
    }
  }

  it("drifts while the page shows", () => {
    expect(redraws(3)).toBe(3);
  });

  it("holds still with Settings' reduced motion", () => {
    document.documentElement.classList.add("motion-reduce");
    try {
      expect(redraws(3)).toBe(0);
    } finally {
      document.documentElement.classList.remove("motion-reduce");
    }
  });

  it("holds still with the system's reduced motion", () => {
    const media = vi.spyOn(window, "matchMedia").mockImplementation((query) => ({
      matches: query === "(prefers-reduced-motion: reduce)", media: query, addEventListener: vi.fn(), removeEventListener: vi.fn(),
    }) as never);
    try {
      expect(redraws(3)).toBe(0);
    } finally {
      media.mockRestore();
    }
  });
});

describe("the suggestion row", () => {
  /** Lays the row out: how wide the chips are, how wide the row and how far it is scrolled. */
  function layout(list: HTMLElement, { content, row, scrolled = 0 }: { content: number; row: number; scrolled?: number }) {
    const size = (element: Element, name: string, value: number) => Object.defineProperty(element, name, { configurable: true, value });
    size(list, "clientWidth", row);
    size(list, "scrollWidth", Math.max(content, row));
    list.scrollLeft = scrolled;
    fireEvent.scroll(list);
  }

  /** The buttons on the line under the chips, in order. */
  const controls = () => within(document.querySelector<HTMLElement>("[data-chip-controls]")!).getAllByRole("button")
    .map((button) => button.getAttribute("aria-label") ?? button.textContent);

  it("has no arrows while every chip fits, only Hide on the line below", () => {
    home();
    const list = screen.getByRole("list", { name: "Suggested next steps" });
    layout(list, { content: 300, row: 300 });
    expect(controls()).toEqual(["Hide"]);
    expect(list.compareDocumentPosition(screen.getByRole("button", { name: "Hide" }))).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
  });

  it("draws Hide like the arrows it follows", () => {
    home();
    layout(screen.getByRole("list", { name: "Suggested next steps" }), { content: 1000, row: 400 });
    expect(controls()).toEqual(["Previous suggestions", "More suggestions", "Hide"]);
    for (const name of controls()) expect(screen.getByRole("button", { name: name! })).toHaveClass("h-7", "min-h-7", "rounded-md", "text-12", "text-faint");
  });

  it("pages through chips that do not fit and keeps focus at each end", async () => {
    home();
    const list = screen.getByRole("list", { name: "Suggested next steps" });
    const scrollBy = vi.fn();
    list.scrollBy = scrollBy;
    layout(list, { content: 1000, row: 400 });
    const more = screen.getByRole("button", { name: "More suggestions" });
    const previous = screen.getByRole("button", { name: "Previous suggestions" });
    expect(list).toHaveAttribute("data-scroll-fade");
    expect(previous).toHaveAttribute("aria-disabled", "true");
    await userEvent.click(previous);
    expect(scrollBy).not.toHaveBeenCalled();
    await userEvent.click(more);
    expect(scrollBy).toHaveBeenCalledWith({ left: 320 });

    layout(list, { content: 1000, row: 400, scrolled: 600 });
    expect(more).toHaveFocus();
    expect(more).toHaveAttribute("aria-disabled", "true");
    expect(previous).toHaveAttribute("aria-disabled", "false");
    await userEvent.click(previous);
    expect(scrollBy).toHaveBeenLastCalledWith({ left: -320 });

    layout(list, { content: 1000, row: 1000 });
    expect(controls()).toEqual(["Hide"]);
  });

  it("brings the whole chip into view on keyboard focus only", () => {
    home();
    const chip = within(screen.getByRole("list", { name: "Suggested next steps" })).getByRole("button");
    const reveal = vi.spyOn(chip, "scrollIntoView").mockImplementation(() => {});
    const keyboard = vi.spyOn(chip, "matches").mockReturnValue(false);
    fireEvent.focus(chip);
    expect(reveal).not.toHaveBeenCalled();
    keyboard.mockReturnValue(true);
    fireEvent.focus(chip);
    expect(keyboard).toHaveBeenLastCalledWith(":focus-visible");
    expect(reveal).toHaveBeenCalledWith({ inline: "nearest", block: "nearest" });
  });
});
