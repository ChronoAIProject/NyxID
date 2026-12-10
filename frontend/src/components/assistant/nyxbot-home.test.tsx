import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useState, type ComponentProps } from "react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { useAuthStore } from "@/stores/auth-store";
import { appI18n } from "@/i18n";
import { NyxBotHome } from "./nyxbot-home";
import { specialist } from "./nyxbot-home-test-fixture";

afterEach(async () => {
  cleanup();
  vi.useRealTimers();
  await appI18n.changeLanguage("en");
  useAuthStore.setState({ user: null });
});

type HomeProps = ComponentProps<typeof NyxBotHome>;
const suggestion = { id: "research", title: "Research a topic", description: "Choose something to learn", prompt: "Research", icon: "search" };

function home(props: Partial<HomeProps> = {}) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const base: HomeProps = {
    userName: "Reader", agents: [], agentsLoading: false, groups: [], bottomInset: 0,
    onChat: vi.fn(), onOpenConversation: vi.fn(), onOpenGroup: vi.fn(), onNewGroup: vi.fn(),
    onNewAgent: vi.fn(), onManageMemory: vi.fn(), nextSteps: [suggestion], onStartNextStep: vi.fn(),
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

const greetingHours = [
  { bucket: "morning", hour: 8 },
  { bucket: "afternoon", hour: 14 },
  { bucket: "evening", hour: 20 },
] as const;
const salutations = {
  en: ["Good morning", "Good afternoon", "Good evening"],
  "zh-CN": ["早上好", "下午好", "晚上好"],
  "zh-TW": ["早安", "午安", "晚上好"],
} as const;
const greetings = Object.entries(salutations).flatMap(([language, phrases]) =>
  greetingHours.flatMap(({ bucket, hour }, index) =>
    [true, false].map((named) => ({
      language, bucket, hour, named, salutation: phrases[index]!,
      variant: named ? "with a name" : "without a name",
    })),
  ),
);

function setLocalHour(hour: number) {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(new Date(2026, 8, 29, hour));
}

function expectGreeting(text: string, emphasis: string) {
  const heading = screen.getByRole("heading", { level: 1 });
  expect(heading.textContent).toBe(text);
  expect(Array.from(heading.querySelectorAll("em"), (node) => node.textContent)).toEqual([emphasis]);
}

it.each(greetings)("renders the $language $bucket greeting $variant", async ({ language, hour, named, salutation }) => {
  await appI18n.changeLanguage(language);
  setLocalHour(hour);
  home({ userName: named ? "  Reader Example  " : "  " });
  if (language === "en") {
    expectGreeting(`${salutation}${named ? ", Reader" : ""}. Here is what got done.`, "done");
  } else {
    expectGreeting(`${salutation}${named ? "，Reader" : ""}。以下是已完成的工作。`, "完成");
  }
});

it("translates the mounted Home greeting after each locale change", async () => {
  await appI18n.changeLanguage("en");
  setLocalHour(8);
  home();
  expectGreeting("Good morning, Reader. Here is what got done.", "done");
  await act(() => appI18n.changeLanguage("zh-CN"));
  expectGreeting("早上好，Reader。以下是已完成的工作。", "完成");
  await act(() => appI18n.changeLanguage("zh-TW"));
  expectGreeting("早安，Reader。以下是已完成的工作。", "完成");
});

it("renders a markup-like name as text without adding emphasis elements", async () => {
  await appI18n.changeLanguage("zh-CN");
  setLocalHour(20);
  home({ userName: "<emphasis>Reader</emphasis>" });
  expectGreeting("晚上好，<emphasis>Reader</emphasis>。以下是已完成的工作。", "完成");
});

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
  const elsewhere = screen.getByRole("button", { name: "New agent" });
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
  const elsewhere = screen.getByRole("button", { name: "New agent" });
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

it("keeps the greeting at rest and presents aggregate activity on static roster avatars", () => {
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
        groups={[]} bottomInset={0} onChat={vi.fn()} onOpenConversation={vi.fn()}
        onOpenGroup={vi.fn()} onNewGroup={vi.fn()} onNewAgent={vi.fn()} onManageMemory={vi.fn()} />
    </QueryClientProvider>,
  );
  expect(container.querySelector('header [data-avatar-activity]')).not.toBeInTheDocument();
  expect(container.querySelector('header [data-avatar-state="idle"]')).toBeInTheDocument();
  expect(container.querySelector('li [data-avatar-activity="working"]')).toBeInTheDocument();
  expect(screen.getByText("Working")).toBeVisible();
  expect(container.querySelector('li [data-avatar-renderer]')).not.toBeInTheDocument();
});
