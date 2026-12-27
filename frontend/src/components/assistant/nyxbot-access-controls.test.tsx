import { ComposerSettings } from "./composer-settings";
import { GroupedList, GroupedRow } from "@/components/ui/grouped-list";
import { modelDisplayName } from "@/lib/assistant/nyxbot-labels";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useAuthStore } from "@/stores/auth-store";
import {
  AccessModeSwitcher,
  ModelSelect,
  ThreadModelSelect,
  modelOptions,
} from "./nyxbot-access-controls";

vi.mock("@tanstack/react-router", async (original) => ({
  ...(await original<typeof import("@tanstack/react-router")>()),
  Link: ({ children, to }: { children: import("react").ReactNode; to: string }) => <a href={to}>{children}</a>,
}));

const at = "2026-10-12T00:00:00Z";
const thread = `nyxa-${"a".repeat(32)}`;
let writes: { method: string; endpoint: string; body: unknown }[];
let settings: Record<string, unknown>;
let modelStatus: number;
let client: QueryClient;

const json = (value: unknown, status = 200) =>
  new Response(JSON.stringify(value), { status, headers: { "content-type": "application/json" } });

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
    capabilities: { billing_available: false, enabled_features: ["assistant:model-controls"] },
  });
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  writes = [];
  modelStatus = 200;
  settings = {
    access_mode: "nyxmode",
    skip_destructive_confirmation: false,
    max_live_subagents: 8,
    max_concurrent_subagent_turns: 3,
    max_live_subagents_limit: 32,
    max_concurrent_subagent_turns_limit: 8,
  };
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    const method = init.method ?? "GET";
    const body = init.body ? (JSON.parse(String(init.body)) as unknown) : null;
    if (method !== "GET") writes.push({ method, endpoint, body });
    if (endpoint === "/assistant/nyxagent/settings") {
      if (method === "PUT") settings = { ...settings, ...(body as object) };
      return json(settings);
    }
    if (endpoint === "/assistant/nyxagent/models") {
      return json([
        { id: "nyxagent/chat", label: "chat", available: true },
        { id: "nyxagent/research", label: "research", available: true },
      ]);
    }
    if (endpoint === `/assistant/nyxagent/conversations/${thread}/model`) {
      if (modelStatus !== 200) {
        return json(
          {
            error: "model_unavailable",
            error_code: 12103,
            message: "The selected model is not available. Choose another model in the model selector.",
          },
          modelStatus,
        );
      }
      return json({
        id: thread,
        title: "Thread",
        model: (body as { model: string }).model,
        created_at: at,
        last_message_at: at,
        message_count: 1,
        active_turn: null,
        context_reset_at: at,
        context_reset_reason: "model_changed",
      });
    }
    return json({ message: "not found" }, 404);
  };
});

afterEach(() => {
  cleanup();
  client.clear();
  globalThis.__nyxidAssistantHttpMock = undefined;
  useAuthStore.getState().setUser(null);
});

function renderWith(node: React.ReactNode) {
  render(<QueryClientProvider client={client}>{node}</QueryClientProvider>);
  return userEvent.setup({ skipHover: true });
}

it.each(["Default model", "Research"])("shows the profile label %s verbatim on Home", async (label) => {
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => json(
    endpoint.endsWith("/models") ? [{ id: "nyxagent/chat", label, available: true }] : settings,
  );
  renderWith(<div data-composer-inline=""><ComposerSettings model="nyxagent/chat" onDraftModelChange={vi.fn()} /></div>);
  const trigger = await screen.findByRole("button", { name: new RegExp("Model and permissions: " + label) });
  expect(trigger.textContent).toBe(label);
});

it("keeps a model NyxAgent no longer offers visible as unavailable", () => {
  const rows = modelOptions([{ id: "nyxagent/chat", label: "chat", available: true }], "nyxagent/old");
  expect(rows).toEqual([
    { id: "nyxagent/old", label: "old", available: false },
    { id: "nyxagent/chat", label: "chat", available: true },
  ]);
  expect(modelOptions(rows, "nyxagent/chat")).toHaveLength(2);
});

it("switches a thread's model through the server", async () => {
  const user = renderWith(<ThreadModelSelect conversationId={thread} model="nyxagent/chat" />);
  const select = await screen.findByRole("combobox", { name: "Model" });
  await waitFor(() => expect(select).toBeEnabled());
  expect(select).toHaveTextContent("Default model");
  await user.click(select);
  await user.click(await screen.findByRole("option", { name: "Research" }));
  await waitFor(() =>
    expect(writes).toEqual([
      {
        method: "PATCH",
        endpoint: `/assistant/nyxagent/conversations/${thread}/model`,
        body: { model: "nyxagent/research" },
      },
    ]),
  );
});

it("shows the server's actionable refusal of a model", async () => {
  modelStatus = 400;
  const user = renderWith(<ThreadModelSelect conversationId={thread} model="nyxagent/chat" />);
  const select = await screen.findByRole("combobox", { name: "Model" });
  await waitFor(() => expect(select).toBeEnabled());
  await user.click(select);
  await user.click(await screen.findByRole("option", { name: "Research" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Choose another model in the model selector");
});

it("shows and switches the workspace access mode from a thread", async () => {
  const user = renderWith(<AccessModeSwitcher />);
  const select = await screen.findByRole("combobox", { name: "Access mode" });
  expect(select).toHaveTextContent("Auto");
  await user.click(select);
  await user.click(await screen.findByRole("option", { name: "Ask every time" }));
  await waitFor(() =>
    expect(writes).toEqual([
      { method: "PUT", endpoint: "/assistant/nyxagent/settings", body: { access_mode: "ask_every_time" } },
    ]),
  );
  await waitFor(() => expect(select).toHaveTextContent("Ask every time"));
});

it("shows an agent's own access mode instead of the switcher", async () => {
  renderWith(<AccessModeSwitcher agentOverride="autopilot" />);
  expect(await screen.findByLabelText("Access mode: Full access (this agent)")).toBeVisible();
  expect(screen.queryByRole("combobox", { name: "Access mode" })).not.toBeInTheDocument();
});

function useExternalUser() {
  const user = useAuthStore.getState().user!;
  useAuthStore.getState().setUser({ ...user, capabilities: { billing_available: false, enabled_features: [] } });
}

it("shows external users only Thinking and Permissions and maps Thinking to research", async () => {
  useExternalUser();
  const select = vi.fn();
  const user = renderWith(<ComposerSettings model="nyxagent/chat" onDraftModelChange={select} />);
  await user.click(await screen.findByRole("button", { name: /Thinking and permissions: Auto/ }));
  expect(screen.queryByRole("menuitem", { name: /^(Model|Reasoning)/ })).not.toBeInTheDocument();
  const toggle = screen.getByRole("menuitemcheckbox", { name: "Thinking mode" });
  expect(toggle).toHaveAttribute("aria-checked", "false");
  await user.click(toggle);
  expect(select).toHaveBeenCalledWith("nyxagent/research");
  expect(writes).toEqual([]);
});

it("turns Thinking off by selecting chat for an existing external thread", async () => {
  useExternalUser();
  const user = renderWith(<ComposerSettings conversationId={thread} model="nyxagent/research" onDraftModelChange={() => {}} />);
  await user.click(await screen.findByRole("button", { name: /Thinking and permissions: Auto, Thinking/ }));
  await user.click(screen.getByRole("menuitemcheckbox", { name: "Thinking mode" }));
  await waitFor(() => expect(writes).toEqual([
    { method: "PATCH", endpoint: `/assistant/nyxagent/conversations/${thread}/model`, body: { model: "nyxagent/chat" } },
  ]));
});

it("disables Thinking during an active turn", async () => {
  useExternalUser();
  const user = renderWith(<ComposerSettings model="nyxagent/chat" active onDraftModelChange={() => {}} />);
  await user.click(await screen.findByRole("button", { name: /Thinking and permissions: Auto/ }));
  expect(screen.getByRole("menuitemcheckbox", { name: "Thinking mode" })).toHaveAttribute("aria-disabled", "true");
});

it("combines concise permissions and models in one menu and saves the selected permission", async () => {
  const user = renderWith(<ComposerSettings conversationId={thread} model="nyxagent/chat" onDraftModelChange={() => {}} />);
  const trigger = await screen.findByRole("button", { name: "Model and permissions: Default model, Auto" });
  await user.click(trigger);
  expect(screen.queryByRole("menuitemradio")).not.toBeInTheDocument();
  expect(screen.queryByRole("menuitemcheckbox", { name: "Thinking mode" })).not.toBeInTheDocument();
  expect(screen.queryByText("Reasoning")).not.toBeInTheDocument();
  await user.click(screen.getByRole("menuitem", { name: /^Permissions/ }));
  expect(screen.getAllByRole("menuitemradio")).toHaveLength(3);
  expect(screen.getByRole("menuitemradio", { name: "Auto" })).toHaveAttribute("aria-checked", "true");
  expect(screen.queryByText(/Acts on ordinary/)).not.toBeInTheDocument();
  await user.click(screen.getByRole("menuitemradio", { name: "Full access" }));
  await waitFor(() => expect(writes).toEqual([
    { method: "PUT", endpoint: "/assistant/nyxagent/settings", body: { access_mode: "autopilot" } },
  ]));
  expect(await screen.findByRole("button", { name: /Model and permissions: Default model, Full access/ })).toBeVisible();
});

function offerEfforts(efforts: string[]) {
  const original = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = (request) => request.endpoint.endsWith("/models")
    ? json([{ id: "nyxagent/chat", label: "chat", available: true,
        default_reasoning_effort: "high", supported_reasoning_efforts: efforts }])
    : original(request);
}

it("shows a single advertised effort as read-only", async () => {
  offerEfforts(["high"]);
  const user = renderWith(<ComposerSettings model="nyxagent/chat" onDraftModelChange={vi.fn()} />);
  await user.click(await screen.findByRole("button", { name: /Default model, Auto/ }));
  expect(await screen.findByRole("menuitem", { name: /Reasoning High/ })).toHaveAttribute("aria-disabled", "true");
});

it.each([["Extra high", "xhigh"], ["Use model default", null]] as const)("saves %s for this thread", async (label, effort) => {
  offerEfforts(["high", "xhigh", "future"]);
  const user = renderWith(<ComposerSettings conversationId={thread} model="nyxagent/chat" reasoningEffort="future" onDraftModelChange={vi.fn()} />);
  await user.click(await screen.findByRole("button", { name: /Default model, Auto/ }));
  await user.click(await screen.findByRole("menuitem", { name: /Reasoning future/ }));
  expect(screen.getByRole("menuitemradio", { name: "future" })).toHaveAttribute("aria-checked", "true");
  expect(screen.getByRole("menuitemradio", { name: /High.*default/i })).toBeVisible();
  await user.click(screen.getByRole("menuitemradio", { name: label }));
  await waitFor(() => expect(writes).toEqual([
    { method: "PATCH", endpoint: `/assistant/nyxagent/conversations/${thread}/model`, body: { model: "nyxagent/chat", reasoning_effort: effort } },
  ]));
});

it("changes an existing thread's model from the combined menu", async () => {
  const user = renderWith(<ComposerSettings conversationId={thread} model="nyxagent/chat" onDraftModelChange={() => {}} />);
  await user.click(await screen.findByRole("button", { name: /Model and permissions: Default model, Auto/ }));
  await user.click(screen.getByRole("menuitem", { name: /^Model / }));
  await user.click(await screen.findByRole("menuitemradio", { name: "Research" }));
  await waitFor(() => expect(writes).toEqual([
    { method: "PATCH", endpoint: `/assistant/nyxagent/conversations/${thread}/model`, body: { model: "nyxagent/research" } },
  ]));
});

it("holds a new thread's selection locally without changing an agent or another thread", async () => {
  const select = vi.fn();
  const user = renderWith(<ComposerSettings model="nyxagent/chat" onDraftModelChange={select} />);
  await user.click(await screen.findByRole("button", { name: /Model and permissions: Default model, Auto/ }));
  await user.click(screen.getByRole("menuitem", { name: /^Model / }));
  await user.click(await screen.findByRole("menuitemradio", { name: "Research" }));
  expect(select).toHaveBeenCalledWith("nyxagent/research");
  expect(writes).toEqual([]);
});

it("locks model changes during a turn and preserves an agent's permission override", async () => {
  const user = renderWith(<ComposerSettings conversationId={thread} model="nyxagent/chat" active
    agentOverride="ask_every_time" onDraftModelChange={() => {}} />);
  await user.click(await screen.findByRole("button", { name: /Model and permissions: Default model, Ask every time/ }));
  await user.click(screen.getByRole("menuitem", { name: /^Model / }));
  for (const item of screen.getAllByRole("menuitemradio")) expect(item).toHaveAttribute("aria-disabled", "true");
  await user.keyboard("{Escape}");
  await user.click(screen.getByRole("button", { name: /Model and permissions:/ }));
  await user.click(screen.getByRole("menuitem", { name: /^Permissions/ }));
  for (const item of screen.getAllByRole("menuitemradio")) expect(item).toHaveAttribute("aria-disabled", "true");
  expect(screen.getByRole("menuitemradio", { name: "Ask every time" })).toHaveAttribute("aria-checked", "true");
  expect(writes).toEqual([]);
});

it("uses actual upstream display names without rewriting them", () => {
  expect(modelDisplayName({ id: "nyxagent/chat", label: "Claude Sonnet 4.5" })).toBe("Claude Sonnet 4.5");
  expect(modelDisplayName({ id: "nyxagent/chat", label: "chat" })).toBe("Default model");
});

it("disables Thinking when NyxAgent does not offer research", async () => {
  useExternalUser();
  const select = vi.fn();
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
    if (endpoint === "/assistant/nyxagent/settings") return json(settings);
    if (endpoint === "/assistant/nyxagent/models") return json([
      { id: "nyxagent/chat", label: "chat", available: true },
      { id: "nyxagent/research", label: "research", available: false },
    ]);
    return json({}, 404);
  };
  const user = renderWith(<ComposerSettings model="nyxagent/chat" onDraftModelChange={select} />);
  await user.click(await screen.findByRole("button", { name: /Thinking and permissions: Auto/ }));
  const toggle = screen.getByRole("menuitemcheckbox", { name: "Thinking mode" });
  expect(toggle).toHaveAttribute("aria-disabled", "true");
  await user.click(toggle);
  expect(select).not.toHaveBeenCalled();
});


it("marks known text-only models in both model pickers without marking unknown models", async () => {
  client.setQueryData(["assistant", "nyxagent", "owner", "models"], [
    { id: "nyxagent/chat", label: "Text model", available: true, input_modalities: ["text"] },
    { id: "nyxagent/research", label: "Unknown model", available: true },
  ]);
  const user = renderWith(<ThreadModelSelect conversationId={thread} model="nyxagent/chat" />);
  await user.click(screen.getByRole("combobox", { name: "Model" }));
  expect(screen.getByRole("option", { name: "Text model Can’t view images" })).toBeVisible();
  expect(screen.getByRole("option", { name: "Unknown model" })).toBeVisible();
  cleanup();
  renderWith(<ComposerSettings model="nyxagent/chat" onDraftModelChange={() => {}} />);
  await user.click(await screen.findByRole("button", { name: /Model and permissions: Text model/ }));
  await user.click(screen.getByRole("menuitem", { name: /^Model / }));
  expect(screen.getByRole("menuitemradio", { name: "Text model Can’t view images" })).toBeVisible();
  expect(screen.getByRole("menuitemradio", { name: "Unknown model" })).toBeVisible();
});

it("preserves image capability notices and routing IDs in the grouped model picker", async () => {
  client.setQueryData(["assistant", "nyxagent", "owner", "models"], [
    { id: "provider/text", label: "Text model", available: true, input_modalities: ["text"] },
    { id: "provider/vision", label: "Vision model", available: true, input_modalities: ["text", "image"] },
    { id: "provider/unknown", label: "Unknown model", available: true },
    { id: "provider/retired", label: "Retired model", available: false, input_modalities: ["text"] },
  ]);
  const onChange = vi.fn();
  const user = renderWith(
    <GroupedList title="Profile">
      <GroupedRow title="Model">
        <ModelSelect grouped label="Agent model" value="provider/text" onChange={onChange} />
      </GroupedRow>
    </GroupedList>,
  );
  const trigger = screen.getByRole("combobox", { name: "Agent model" });
  expect(trigger).toHaveAttribute("data-slot", "grouped-select");
  await user.click(trigger);
  expect(screen.getByRole("option", { name: "Text model Can’t view images" })).toBeVisible();
  expect(screen.getByRole("option", { name: "Vision model" })).toBeVisible();
  expect(screen.getByRole("option", { name: "Retired model (unavailable) Can’t view images" })).toHaveAttribute("aria-disabled", "true");
  await user.click(screen.getByRole("option", { name: "Unknown model" }));
  expect(onChange).toHaveBeenCalledExactlyOnceWith("provider/unknown");
  expect(writes).toEqual([]);
});

it("keeps Auto first when the saved choice leaves the allowed list", () => {
  const auto = { id: "auto", label: "Auto", available: true };
  expect(modelOptions([auto], "nyxagent/removed")).toEqual([
    auto, { id: "nyxagent/removed", label: "removed", available: false },
  ]);
});

it("saves Thinking as an Auto preference in a policy cohort", async () => {
  const user = useAuthStore.getState().user!;
  useAuthStore.getState().setUser({ ...user, capabilities: { billing_available: false, enabled_features: ["assistant:model-policy"] } });
  const choose = vi.fn();
  const events = renderWith(<ComposerSettings model="auto" onDraftModelChange={choose} />);
  await events.click(await screen.findByRole("button", { name: /Model and permissions/ }));
  await events.click(await screen.findByRole("menuitemcheckbox", { name: "Thinking mode" }));
  expect(choose).toHaveBeenCalledWith("auto-thinking");
});

it("shows the inherited Auto Thinking preference as available in the model picker", () => {
  const auto = { id: "auto", label: "Auto", available: true };
  expect(modelOptions([auto], "auto-thinking")).toEqual([
    auto,
    { id: "auto-thinking", label: "auto-thinking", available: true },
  ]);
});
