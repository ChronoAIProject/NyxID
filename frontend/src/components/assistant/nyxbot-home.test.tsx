import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useState, type ComponentProps } from "react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";
import { useAuthStore } from "@/stores/auth-store";
import { DITHER_CELL } from "@/lib/ordered-dither";
import { AwayList, NyxBotHome } from "./nyxbot-home";
import { ASSISTANT_CONTACT_SHADOW } from "./ui/surfaces";
import { HOME_DITHER, ORBIT_SECONDS, ditherInks, ditherWeights } from "./dither-field";

// Home reads the automations; without this the tests would call a real server.
const triggers = vi.hoisted(() => ({ rows: [] as unknown[] }));
vi.mock("@/hooks/use-triggers", async (original) => ({
  ...(await original<typeof import("@/hooks/use-triggers")>()),
  useTriggers: () => ({ data: { triggers: triggers.rows }, isPending: false, isError: false }),
}));

afterEach(() => {
  cleanup();
  triggers.rows = [];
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

describe("the page's dither", () => {
  const QUIET = { left: 40, top: 0, right: 100, bottom: 60 };
  const size = { width: 140, height: 90 };
  function inks(seconds: number) {
    const weights = ditherWeights(size.width, size.height, [QUIET], { x: 20, y: 20 });
    const cells = new Uint8Array(size.width * size.height);
    ditherInks(HOME_DITHER, cells, weights, size.width, size.height, seconds);
    return (x: number, y: number) => cells[y * size.width + x]!;
  }
  function share(at: (x: number, y: number) => number, left: number, top: number, right: number, bottom: number) {
    let inked = 0;
    for (let y = top; y < bottom; y++) for (let x = left; x < right; x++) if (at(x, y)) inked++;
    return inked / ((right - left) * (bottom - top));
  }

  it("reaches both sides and the bottom, and stays faint behind the text, all through its turn", () => {
    // Bands as deep as the matrix, so each holds all of its thresholds.
    for (let seconds = 0; seconds < ORBIT_SECONDS; seconds += ORBIT_SECONDS / 8) {
      const at = inks(seconds);
      expect(share(at, 0, 0, 8, size.height)).toBeGreaterThan(0.2);
      expect(share(at, size.width - 8, 0, size.width, size.height)).toBeGreaterThan(0.2);
      expect(share(at, 0, size.height - 8, size.width, size.height)).toBeGreaterThan(0.2);
      const { left, top, right, bottom } = QUIET;
      expect(share(at, left, top, right, bottom)).toBeLessThan(0.12);
      for (let y = top; y < bottom; y++) for (let x = left; x < right; x++) expect(at(x, y)).toBeLessThan(2);
    }
  });

  it("rises without a step past the text", () => {
    const weights = ditherWeights(size.width, size.height, [QUIET], { x: 20, y: 20 });
    for (let x = 1; x < size.width; x++) expect(Math.abs(weights[x]! - weights[x - 1]!)).toBeLessThan(0.1);
  });

  it("is one inert picture behind the scroller, filling the page", () => {
    const measure = vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(1000);
    const tall = vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(700);
    const draw = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(context() as never);
    try {
      const { container } = home();
      const art = container.querySelector<HTMLCanvasElement>("canvas[data-home-dither]")!;
      expect(container.querySelectorAll("canvas[data-home-dither]")).toHaveLength(1);
      expect(art).toHaveAttribute("aria-hidden", "true");
      expect(art).toHaveClass("pointer-events-none", "-z-10", "forced-colors:hidden");
      // Night only: weaker, so the dots stay below the glow.
      expect([...art.classList].filter((name) => name.includes("opacity"))).toEqual(["dark:opacity-60"]);
      // Outside the scroller, so scrolling never moves or redraws it.
      expect(art.closest("[data-chat-transcript]")).toBeNull();
      expect(art.parentElement).toHaveClass("overflow-hidden");
      expect(art.parentElement).toContainElement(container.querySelector<HTMLElement>("[data-chat-transcript]"));
      expect(art.width * DITHER_CELL).toBeGreaterThanOrEqual(1000);
      expect(art.height * DITHER_CELL).toBeGreaterThanOrEqual(700);
    } finally {
      for (const spy of [measure, tall, draw]) spy.mockRestore();
    }
  });

  it("never shows through the boxes", () => {
    const { container } = home();
    // Every box on Home paints the solid panel colour.
    expect(container.querySelector("[data-chat-transcript]")).toHaveClass("[--color-box:var(--color-panel)]");
    for (const text of [/All caught up/, /Nothing scheduled/]) expect(screen.getByText(text)).toHaveClass("bg-box");
  });

  const putImageData = vi.fn();
  const context = () => ({
    createImageData: (width: number, height: number) => ({ data: new Uint8ClampedArray(width * height * 4) }),
    putImageData,
    fillRect: vi.fn(),
  });

  /** Runs `frames` animation frames, 100ms apart, and counts how often the picture is redrawn. */
  function redraws(frames: number) {
    let pending: FrameRequestCallback | undefined;
    let now = performance.now();
    const spies = [
      vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(120),
      vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(90),
      vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(context() as never),
      vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => { pending = callback; return 1; }),
    ];
    try {
      home();
      expect(putImageData).toHaveBeenCalled();
      putImageData.mockClear();
      for (let frame = 0; frame < frames; frame++) {
        const run = pending;
        pending = undefined;
        now += 100;
        run?.(now);
      }
      return putImageData.mock.calls.length;
    } finally {
      putImageData.mockClear();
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
  /**
   * Lays the row out in a browser's place: how wide the chips are together, how
   * wide the column and how far the list is scrolled. Hide is 40px wide.
   */
  let seen: { root: Element | Document | null | undefined; targets: Element[]; notify: () => void } | undefined;
  beforeEach(() => {
    vi.stubGlobal("IntersectionObserver", class {
      private readonly record;
      constructor(notify: () => void, options: IntersectionObserverInit) {
        this.record = { root: options.root, targets: [] as Element[], notify };
        seen = this.record;
      }
      observe(target: Element) { this.record.targets.push(target); }
      disconnect() { this.record.targets.length = 0; }
    });
  });
  afterEach(() => vi.unstubAllGlobals());
  function layout(list: HTMLElement, { content, row, scrolled = 0 }: { content: number; row: number; scrolled?: number }) {
    const rect = (element: Element, left: number, width: number) =>
      vi.spyOn(element, "getBoundingClientRect").mockReturnValue(new DOMRect(left, 0, width, 44));
    const size = (name: string, value: number) => Object.defineProperty(list, name, { configurable: true, value });
    const chips = [...list.children];
    chips.forEach((chip, index) => rect(chip, index * content / chips.length - scrolled, content / chips.length));
    rect(list.parentElement!, 0, row);
    rect(screen.getByRole("button", { name: "Hide" }).parentElement!, 0, 40);
    size("clientWidth", row);
    size("scrollWidth", Math.max(content, row));
    list.scrollLeft = scrolled;
    // An end of the row was cut off or showed whole again.
    act(() => seen!.notify());
  }

  /** The buttons after the chips, in order. */
  const controls = () => within(document.querySelector<HTMLElement>("[data-chip-controls]")!).getAllByRole("button")
    .map((button) => button.getAttribute("aria-label") ?? button.textContent);

  it("ends the line of chips with Hide while both fit", () => {
    home();
    const list = screen.getByRole("list", { name: "Suggested next steps" });
    layout(list, { content: 300, row: 600 });
    expect(controls()).toEqual(["Hide"]);
    expect(list.parentElement).not.toHaveClass("flex-wrap");
    expect(list).toHaveClass("flex-1");
    expect(document.querySelector("[data-chip-controls]")).toHaveClass("ml-auto", "shrink-0");
    expect(seen!.root).toBe(list);
    expect(seen!.targets).toEqual([list.firstElementChild]);
  });

  it("moves Hide under a full line, after the arrows, without giving up its focus", () => {
    home();
    const list = screen.getByRole("list", { name: "Suggested next steps" });
    const hide = screen.getByRole("button", { name: "Hide" });
    hide.focus();
    layout(list, { content: 1000, row: 400 });
    expect(controls()).toEqual(["Previous suggestions", "More suggestions", "Hide"]);
    expect(list.parentElement).toHaveClass("flex-wrap");
    expect(list).toHaveClass("basis-full");
    expect(hide).toHaveFocus();
    layout(list, { content: 300, row: 600 });
    expect(controls()).toEqual(["Hide"]);
    expect(hide).toHaveFocus();
  });

  it("shows arrows only when the chips themselves scroll, and settles at once either way", () => {
    home();
    const list = screen.getByRole("list", { name: "Suggested next steps" });
    // 300 of chips and 8 around them; Hide adds 40 and 10 more.
    for (const [row, lines, names] of [
      [358, 1, ["Hide"]],
      [357, 2, ["Hide"]],
      [308, 2, ["Hide"]],
      [306, 2, ["Previous suggestions", "More suggestions", "Hide"]],
      [308, 2, ["Hide"]],
      [358, 1, ["Hide"]],
    ] as const) {
      for (let again = 0; again < 3; again++) {
        layout(list, { content: 300, row, scrolled: again });
        expect(list.parentElement!.classList.contains("flex-wrap"), String(row)).toBe(lines === 2);
        expect(controls(), String(row)).toEqual(names);
      }
    }
  });

  it("gives chips the composer's one border and contact shadow, without a second outline", () => {
    home();
    for (const chip of within(screen.getByRole("list", { name: "Suggested next steps" })).getAllByRole("button")) {
      expect(chip).toHaveClass("border", "border-line", ASSISTANT_CONTACT_SHADOW, "dark:shadow-none");
      expect(chip).not.toHaveClass("shadow-box");
    }
  });

  it("draws Hide like the arrows it follows", () => {
    home();
    layout(screen.getByRole("list", { name: "Suggested next steps" }), { content: 1000, row: 400 });
    for (const name of controls()) expect(screen.getByRole("button", { name: name! })).toHaveClass("h-7", "min-w-7", "rounded-md", "text-12", "text-faint");
    // Icon buttons size themselves from their padding, which would make the arrows shorter.
    expect(document.querySelector("[data-chip-controls] [data-icon-button]")).toBeNull();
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

    layout(list, { content: 1000, row: 1100 });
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
