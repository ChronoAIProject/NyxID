import { appI18n } from "@/i18n";
import { LANGUAGE_STORAGE_KEY } from "@/i18n/language";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useAuthStore } from "@/stores/auth-store";
import type { AssistantOnboarding } from "@/schemas/assistant-onboarding";
import { FirstRunIntro } from "./first-run-intro";
import { NextStepCards } from "./next-step-cards";

// The live replays render the real chat bubbles, which need the app's router.
vi.mock("./live-replay", () => ({
  LiveReplay: ({ label }: { label: string }) => <figure aria-label={label} />,
}));

const at = "2026-11-04T00:00:00Z";
let writes: { method: string; endpoint: string; body: unknown }[];
let client: QueryClient;

const step = (id: string, title: string) => ({
  id,
  title,
  description: `${title} description`,
  prompt: `Please ${title.toLowerCase()}`,
  icon: "mail",
});

const state = (overrides: Partial<AssistantOnboarding> = {}): AssistantOnboarding => ({
  show_intro: true,
  suggestions_hidden: false,
  intro_version: 1,
  profile: null,
  topics: [
    { id: "inbox", label: "Email & inbox", icon: "mail", work_styles: ["solo", "team", "business"] },
    { id: "research", label: "Research & news", icon: "search", work_styles: ["solo", "team"] },
    { id: "sales", label: "Sales & leads", icon: "target", work_styles: ["business"] },
  ],
  work_styles: [
    { id: "solo", label: "Just me", icon: "user" },
    { id: "team", label: "My team", icon: "users" },
    { id: "business", label: "My business", icon: "store" },
  ],
  recommendations: [step("connect_inbox", "Connect your inbox")],
  ...overrides,
});

const json = (value: unknown) =>
  new Response(JSON.stringify(value), { status: 200, headers: { "content-type": "application/json" } });

beforeEach(() => {
  useAuthStore.getState().setUser({
    id: "owner",
    email: "owner@example.com",
    display_name: "Owner",
    avatar_url: null,
    email_verified: true,
    mfa_enabled: false,
    is_admin: false,
    is_active: true,
    created_at: at,
    capabilities: { billing_available: false, enabled_features: [] },
  });
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  writes = [];
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    const method = init.method ?? "GET";
    const body = init.body ? (JSON.parse(String(init.body)) as unknown) : null;
    if (method !== "GET") writes.push({ method, endpoint, body });
    if (endpoint === "/assistant/nyxagent/onboarding" && method === "PUT") {
      return json(
        state({
          show_intro: false,
          recommendations: [step("research_specialist", "Create a Research specialist")],
        }),
      );
    }
    return json({});
  };
});

afterEach(() => {
  cleanup();
  globalThis.__nyxidAssistantHttpMock = undefined;
});

function renderIntro(
  onStart = vi.fn(),
  onOpenChange = vi.fn(),
  onTour?: () => void,
) {
  render(
    <QueryClientProvider client={client}>
      <FirstRunIntro
        open
        state={state()}
        onOpenChange={onOpenChange}
        onStart={onStart}
        onTour={onTour}
      />
    </QueryClientProvider>,
  );
  return { onStart, onOpenChange };
}

it("a first-timer is greeted by name before the questions", async () => {
  const user = userEvent.setup();
  renderIntro();
  expect(screen.getByRole("heading", { name: "Welcome, Owner" })).toBeTruthy();
  expect(screen.queryByLabelText(/Step 1 of/)).toBeNull();
  await user.click(screen.getByRole("button", { name: "Let's get started" }));
  expect(screen.getByRole("heading", { name: "Let's set NyxBot up for you" })).toBeTruthy();
  // The greeting is not a step to go back to.
  expect(screen.queryByRole("button", { name: "Back" })).toBeNull();
});

it("switches the welcome and subsequent intro steps in place", async () => {
  const user = userEvent.setup();
  renderIntro();
  try {
    const language = screen.getByRole("combobox", { name: "Language" });
    await user.selectOptions(language, "zh-CN");
    expect(await screen.findByRole("heading", { name: "欢迎，Owner" })).toBeVisible();
    await user.keyboard("{ArrowRight}");
    expect(screen.getByRole("heading", { name: "欢迎，Owner" })).toBeVisible();
    await user.selectOptions(language, "zh-TW");
    expect(await screen.findByRole("heading", { name: "歡迎，Owner" })).toBeVisible();
    expect(localStorage.getItem(LANGUAGE_STORAGE_KEY)).toBe("zh-TW");
    await user.click(screen.getByRole("button", { name: "開始吧" }));
    expect(screen.getByRole("heading", { name: "讓我們為你設定 NyxBot" })).toBeVisible();
    expect(writes).toEqual([]);
  } finally {
    cleanup();
    await appI18n.changeLanguage("en");
  }
});

it("skipping from the greeting records a skipped intro", async () => {
  const user = userEvent.setup();
  const { onOpenChange } = renderIntro();
  await user.click(screen.getByRole("button", { name: "Skip for now" }));
  expect(onOpenChange).toHaveBeenCalledWith(false);
  await waitFor(() =>
    expect(writes).toEqual([
      {
        method: "PUT",
        endpoint: "/assistant/nyxagent/onboarding",
        body: { outcome: "skipped", topics: [], work_style: null },
      },
    ]),
  );
});

it("skipping saves the picks as a skipped intro and closes", async () => {
  const user = userEvent.setup();
  const { onOpenChange } = renderIntro();
  await user.click(screen.getByRole("button", { name: "Let's get started" }));
  await user.click(screen.getByRole("checkbox", { name: /Email & inbox/ }));
  await user.click(screen.getByRole("button", { name: "Skip intro" }));
  expect(onOpenChange).toHaveBeenCalledWith(false);
  await waitFor(() =>
    expect(writes).toEqual([
      {
        method: "PUT",
        endpoint: "/assistant/nyxagent/onboarding",
        body: { outcome: "skipped", topics: ["inbox"], work_style: null },
      },
    ]),
  );
});

it("finishing saves once and starts a ranked next step", async () => {
  const user = userEvent.setup();
  const { onStart, onOpenChange } = renderIntro();
  await user.click(screen.getByRole("button", { name: "Let's get started" }));
  await user.click(screen.getByRole("checkbox", { name: /Research & news/ }));
  await user.click(screen.getByRole("radio", { name: /My team/ }));
  await user.click(screen.getByRole("button", { name: "Continue" }));
  expect(screen.getByRole("heading", { name: "Meet NyxBot, your chief of staff" })).toBeTruthy();
  await user.click(screen.getByRole("button", { name: "Next" }));
  await user.click(screen.getByRole("button", { name: "Next" }));
  expect(screen.getByRole("heading", { name: "You stay in control" })).toBeTruthy();
  await user.click(screen.getByRole("button", { name: "Next" }));
  const start = await screen.findByRole("button", { name: /Create a Research specialist/ });
  await user.click(start);
  expect(onOpenChange).toHaveBeenCalledWith(false);
  expect(onStart).toHaveBeenCalledWith(
    expect.objectContaining({ id: "research_specialist", prompt: "Please create a research specialist" }),
  );
  expect(writes).toEqual([
    {
      method: "PUT",
      endpoint: "/assistant/nyxagent/onboarding",
      body: { outcome: "completed", topics: ["research"], work_style: "team" },
    },
  ]);
});

it("the last step offers the on-screen tour", async () => {
  const user = userEvent.setup();
  const onTour = vi.fn();
  const { onOpenChange } = renderIntro(vi.fn(), vi.fn(), onTour);
  await user.click(screen.getByRole("button", { name: "Let's get started" }));
  for (const name of ["Continue without picking", "Next", "Next", "Next"]) {
    await user.click(screen.getByRole("button", { name }));
  }
  await user.click(await screen.findByRole("button", { name: "Show me around" }));
  expect(onOpenChange).toHaveBeenCalledWith(false);
  expect(onTour).toHaveBeenCalledTimes(1);
  expect(writes.map((write) => (write.body as { outcome: string }).outcome)).toEqual(["completed"]);
});

it("topics follow who NyxBot is for and drop picks that no longer apply", async () => {
  const user = userEvent.setup();
  renderIntro();
  await user.click(screen.getByRole("button", { name: "Let's get started" }));
  expect(screen.queryByRole("checkbox", { name: /Sales & leads/ })).toBeNull();
  await user.click(screen.getByRole("checkbox", { name: /Research & news/ }));
  await user.click(screen.getByRole("checkbox", { name: /Email & inbox/ }));
  await user.click(screen.getByRole("radio", { name: /My business/ }));
  // Leaving pills fade out first, then the list settles.
  await waitFor(() => expect(screen.queryByRole("checkbox", { name: /Research & news/ })).toBeNull());
  expect(screen.getByRole("checkbox", { name: /Email & inbox/ })).toBeTruthy();
  await user.click(screen.getByRole("checkbox", { name: /Sales & leads/ }));
  await user.click(screen.getByRole("button", { name: "Skip intro" }));
  await waitFor(() =>
    expect(writes[0]?.body).toEqual({ outcome: "skipped", topics: ["inbox", "sales"], work_style: "business" }),
  );
});

it("step bars jump anywhere; suggestions show at once and later changes save again", async () => {
  const user = userEvent.setup();
  renderIntro();
  await user.click(screen.getByRole("button", { name: "Let's get started" }));
  await user.click(screen.getByRole("button", { name: /Step 5 of 5: First steps/ }));
  // Suggestions show while the save runs.
  expect(
    screen.getAllByRole("button", { name: /Connect your inbox|Create a Research specialist/ }).length,
  ).toBeGreaterThan(0);
  await user.click(screen.getByRole("button", { name: /Step 1 of 5: Your picks/ }));
  await user.click(screen.getByRole("checkbox", { name: /Email & inbox/ }));
  await user.click(screen.getByRole("button", { name: /Step 5 of 5: First steps/ }));
  await waitFor(() =>
    expect(writes.map((write) => (write.body as { topics: string[] }).topics)).toEqual([[], ["inbox"]]),
  );
});

it("arrow keys move between intro screens", async () => {
  const user = userEvent.setup();
  renderIntro();
  await user.click(screen.getByRole("button", { name: "Let's get started" }));
  await user.click(screen.getByRole("checkbox", { name: /Email & inbox/ }));
  await user.keyboard("{ArrowRight}");
  expect(screen.getByRole("heading", { name: "Meet NyxBot, your chief of staff" })).toBeTruthy();
  await user.keyboard("{ArrowLeft}");
  expect(screen.getByRole("heading", { name: "Let's set NyxBot up for you" })).toBeTruthy();
  expect(screen.getByRole("checkbox", { name: /Email & inbox/ }).getAttribute("aria-checked")).toBe("true");
});

it("next-step cards start their step and carry no per-card dismiss", async () => {
  const user = userEvent.setup();
  const onStart = vi.fn();
  render(<QueryClientProvider client={client}><NextStepCards steps={[step("connect_inbox", "Connect your inbox")]} onStart={onStart} /></QueryClientProvider>);
  expect(screen.queryByRole("button", { name: /Dismiss/ })).toBeNull();
  await user.click(screen.getByRole("button", { name: /Connect your inbox description/ }));
  expect(onStart).toHaveBeenCalledTimes(1);
});

it.each(["cards", "chips"] as const)("sends the localized sample directly from %s", async (variant) => {
  const sample = {
    id: "sample_meeting_notes",
    title: "Turn sample notes into a to-do list",
    description: "Try it with a sample meeting note. No apps to connect.",
    prompt: "Turn this sample meeting note into a to-do list here in chat. Include who is responsible and when each task is due. Maya will send the draft by Thursday. Leo will review it by Friday. We still need someone to book a room.",
    icon: "file-text",
    connect: false,
  };
  const onStart = vi.fn();
  try {
    await appI18n.changeLanguage("zh-TW");
    render(
      <QueryClientProvider client={client}>
        <NextStepCards steps={[sample]} onStart={onStart} variant={variant} />
      </QueryClientProvider>,
    );
    await userEvent.click(screen.getByRole("button", { name: /將範例筆記整理成待辦清單/ }));
    expect(onStart).toHaveBeenCalledExactlyOnceWith({
      ...sample, prompt: expect.stringMatching(/待辦清單.*Maya.*週四.*Leo.*週五/),
    });
  } finally {
    cleanup();
    await appI18n.changeLanguage("en");
  }
});

it("renders Chinese replay guidance, step tooltips and API recommendations including after returning Home", async () => {
  try {
    await appI18n.changeLanguage("zh-CN");
    const onStart = vi.fn();
    const recommendation = {
      id: "morning_brief",
      title: "Get a daily brief",
      description: "A short weekday summary of what needs you, every morning.",
      prompt: "Set up a weekday morning brief at 8am covering my calendar, important email and anything I should know.",
      icon: "sunrise",
    };
    renderIntro();
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: /让我们开始|开始吧|开始使用/ }));
    const chief = screen.getByTitle("幕僚长");
    expect(chief.getAttribute("aria-label")).toContain("幕僚长");
    await user.click(chief);
    expect(screen.getByText(/只.*NyxID|通过 NyxID/)).toBeTruthy();
    cleanup();
    render(<QueryClientProvider client={client}><NextStepCards steps={[recommendation]} onStart={onStart} /></QueryClientProvider>);
    await user.click(screen.getByRole("button", { name: /获取每日简报/ }));
    expect(onStart).toHaveBeenCalledWith({ ...recommendation, prompt: expect.stringContaining("每个工作日") });
  } finally {
    cleanup();
    await appI18n.changeLanguage("en");
  }
});
