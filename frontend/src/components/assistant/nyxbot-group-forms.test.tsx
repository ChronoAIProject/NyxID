import { confirmChanges } from "@/test-helpers/confirm-changes";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useAuthStore } from "@/stores/auth-store";
import type { AssistantAgent, AssistantGroup } from "@/schemas/assistant-nyxagent";
import { GroupSettingsDialog, NewGroupDialog } from "./nyxbot-group-forms";

let orgs: { id: string; your_role: string; display_name: string }[] = [];
let orgEnabled = false;
let collaborationAvailable = false;
vi.mock("@/hooks/use-orgs", () => ({ useOrgs: () => ({ data: orgs }) }));
vi.mock("@/hooks/use-feature-flag", () => ({ useFeature: () => orgEnabled }));
vi.mock("@/hooks/use-collaboration-groups", async (original) => ({
  ...await original<typeof import("@/hooks/use-collaboration-groups")>(),
  useCollaborationAvailable: () => ({ data: collaborationAvailable }),
}));
vi.mock("@/hooks/use-org-members", () => ({ useOrgMembers: () => ({ data: [
  { user_id: "owner", display_name: "Owner", role: "admin", revoked_at: null },
  { user_id: "blair", display_name: "Blair", role: "member", revoked_at: null },
  { user_id: "viewer", display_name: "Viewer", role: "viewer", revoked_at: null },
  { user_id: "revoked", display_name: "Revoked", role: "member", revoked_at: "2026-01-01" },
] }) }));

const at = "2026-09-29T00:00:00Z";

function agent(fields: Partial<AssistantAgent>): AssistantAgent {
  return {
    id: "agent-nyxbot",
    kind: "nyxbot",
    name: "NyxBot",
    description: "",
    display_name: null,
    persona: null,
    specialty: null,
    created_by: "user",
    status: "idle",
    services: [],
    account_read: true,
    guest_access: {},
    pending_requests: [],
    last_reply: null,
    home_conversation_id: null,
    memory_count: 0,
    created_at: at,
    last_active_at: at,
    destroyed_at: null,
    pending_acknowledgements: 0,
    channels: [],
    ...fields,
  };
}

const AGENTS = [
  agent({}),
  agent({ id: "agent-researcher", kind: "specialist", name: "researcher", description: "Finds issues" }),
  agent({ id: "agent-old", kind: "specialist", name: "old", status: "destroyed", destroyed_at: at }),
];

const GROUP: AssistantGroup = {
  id: "nyxg-1",
  name: "Launch crew",
  members: [
    { id: "agent-nyxbot", name: "NyxBot", kind: "nyxbot", destroyed: false, working: false },
    { id: "agent-old", name: "old", kind: "specialist", destroyed: true, working: false },
  ],
  lead_agent_id: "agent-nyxbot",
  working_agent_ids: [],
  message_count: 1,
  last_message_at: at,
  created_at: at,
};

let requests: { method: string; endpoint: string; body: unknown }[];
let respond: (method: string) => Response;
let client: QueryClient;

beforeEach(() => {
  collaborationAvailable = false;
  orgs = [];
  orgEnabled = false;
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
  });
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  requests = [];
  respond = (method) =>
    method === "DELETE"
      ? new Response(null, { status: 204 })
      : new Response(JSON.stringify(GROUP), { status: method === "POST" ? 201 : 200 });
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    const method = init.method ?? "GET";
    requests.push({ method, endpoint, body: init.body ? JSON.parse(String(init.body)) : undefined });
    return respond(method);
  };
});

afterEach(() => {
  cleanup();
  client.clear();
  globalThis.__nyxidAssistantHttpMock = undefined;
  useAuthStore.getState().setUser(null);
});

it("preselects NyxBot, offers live agents only, and creates the group", async () => {
  const user = userEvent.setup();
  const onCreated = vi.fn();
  render(
    <QueryClientProvider client={client}>
      <NewGroupDialog agents={AGENTS} onClose={vi.fn()} onCreated={onCreated} />
    </QueryClientProvider>,
  );
  const dialog = screen.getByRole("dialog", { name: "New crew" });
  expect(within(dialog).getByRole("checkbox", { name: /NyxBot/ })).toBeChecked();
  expect(within(dialog).queryByRole("checkbox", { name: /old/ })).not.toBeInTheDocument();
  expect(
    within(dialog).queryByRole("button", { name: "Create crew" }),
  ).toBeDisabled();
  await user.type(within(dialog).getByRole("textbox", { name: "Name" }), "Launch crew");
  await user.click(within(dialog).getByRole("checkbox", { name: /researcher/ }));
  await user.click(within(dialog).getByRole("button", { name: "Create crew" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalledWith(GROUP));
  expect(requests).toContainEqual({
    method: "POST",
    endpoint: "/assistant/nyxagent/groups",
    body: { name: "Launch crew", member_agent_ids: ["agent-nyxbot", "agent-researcher"] },
  });
});

it("shows the server's refusal", async () => {
  const user = userEvent.setup();
  respond = () =>
    new Response(JSON.stringify({ error: "conflict", message: "researcher was destroyed" }), { status: 409 });
  render(
    <QueryClientProvider client={client}>
      <NewGroupDialog agents={AGENTS} onClose={vi.fn()} onCreated={vi.fn()} />
    </QueryClientProvider>,
  );
  await user.type(screen.getByRole("textbox", { name: "Name" }), "Crew");
  await user.click(screen.getByRole("button", { name: "Create crew" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("researcher was destroyed");
});

it("saves only what changed", async () => {
  const user = userEvent.setup();
  const onOpenChange = vi.fn();
  const live = { ...GROUP, members: [GROUP.members[0]!] };
  render(
    <QueryClientProvider client={client}>
      <GroupSettingsDialog
        group={live}
        agents={AGENTS}
        open
        onOpenChange={onOpenChange}
        onDeleted={vi.fn()}
      />
    </QueryClientProvider>,
  );
  const dialog = screen.getByRole("dialog", { name: "Group settings" });
  expect(
    within(dialog).queryByRole("button", { name: "Save" }),
  ).toBeDisabled();
  const name = within(dialog).getByRole("textbox", { name: "Name" });
  await user.clear(name);
  await user.type(name, "Release crew");
  await user.click(within(dialog).getByRole("button", { name: "Save" }));
  await confirmChanges();
  await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  expect(requests).toContainEqual({
    method: "PATCH",
    endpoint: "/assistant/nyxagent/groups/nyxg-1",
    body: { name: "Release crew" },
  });
});

it("shows a destroyed member unchecked and drops it on save (the server refuses it)", async () => {
  const user = userEvent.setup();
  const onOpenChange = vi.fn();
  render(
    <QueryClientProvider client={client}>
      <GroupSettingsDialog
        group={GROUP}
        agents={AGENTS}
        open
        onOpenChange={onOpenChange}
        onDeleted={vi.fn()}
      />
    </QueryClientProvider>,
  );
  const dialog = screen.getByRole("dialog", { name: "Group settings" });
  const old = within(dialog).getByRole("checkbox", { name: /old/ });
  expect(old).not.toBeChecked();
  expect(old).toBeDisabled();
  expect(dialog).toHaveTextContent("Destroyed — removed when you save");
  // Nothing else changed, but saving removes the destroyed member.
  const save = within(dialog).getByRole("button", {
    name: "Remove unavailable agents",
  });
  expect(save).toBeEnabled();
  await user.click(save);
  await confirmChanges();
  await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  expect(requests).toContainEqual({
    method: "PATCH",
    endpoint: "/assistant/nyxagent/groups/nyxg-1",
    body: { member_agent_ids: ["agent-nyxbot"] },
  });
});

it.each([false, true])("keeps crew removal reviewable and preserves a rejected draft (refused: %s)", async (refused) => {
  const user = userEvent.setup();
  const onOpenChange = vi.fn();
  const group = {
    ...GROUP,
    members: [
      GROUP.members[0]!,
      { id: "agent-researcher", name: "researcher", kind: "specialist" as const, destroyed: false, working: true },
    ],
    working_agent_ids: ["agent-researcher"],
  };
  if (refused) {
    respond = () => new Response(JSON.stringify({
      error: "turn_active",
      message: "A new turn started. Wait for it to finish, then try again.",
    }), { status: 409 });
  }
  render(
    <QueryClientProvider client={client}>
      <GroupSettingsDialog group={group} agents={AGENTS} open onOpenChange={onOpenChange} onDeleted={vi.fn()} />
    </QueryClientProvider>,
  );
  const explanation = screen.getByText(/Removing an agent stops its crew work/);
  expect(explanation.closest("[data-grouped-footer]")).not.toBeNull();
  expect(explanation).toHaveTextContent("Re-adding starts a new thread. Published crew messages stay.");
  expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  const member = screen.getByRole("checkbox", { name: /researcher/ });
  await user.click(member);
  expect(requests.some((request) => request.method === "PATCH")).toBe(false);
  await user.click(screen.getByRole("button", { name: "Save" }));
  await confirmChanges();
  await waitFor(() => expect(requests).toContainEqual({
    method: "PATCH",
    endpoint: "/assistant/nyxagent/groups/nyxg-1",
    body: { member_agent_ids: ["agent-nyxbot"] },
  }));
  if (refused) {
    expect(await screen.findByRole("alert")).toHaveTextContent("A new turn started.");
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(member).not.toBeChecked();
    expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByRole("dialog", { name: "Discard unsaved changes?" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Keep editing" }));
    expect(member).not.toBeChecked();
  } else {
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  }
});

it("deletes only after confirmation", async () => {
  const user = userEvent.setup();
  const onDeleted = vi.fn();
  render(
    <QueryClientProvider client={client}>
      <GroupSettingsDialog group={GROUP} agents={AGENTS} open onOpenChange={vi.fn()} onDeleted={onDeleted} />
    </QueryClientProvider>,
  );
  await user.click(
    within(screen.getByRole("region", { name: "Group actions" })).getByRole(
      "button",
      {
        name: "Delete",
      },
    ),
  );
  expect(requests.some((request) => request.method === "DELETE")).toBe(false);
  const confirm = screen.getByRole("dialog", { name: "Delete Launch crew?" });
  await user.click(within(confirm).getByRole("button", { name: "Delete group" }));
  await waitFor(() => expect(onDeleted).toHaveBeenCalledOnce());
  expect(requests).toContainEqual({
    method: "DELETE",
    endpoint: "/assistant/nyxagent/groups/nyxg-1",
    body: undefined,
  });
});

it("creates an organization group with only its agents and eligible participants", async () => {
  orgs = [{ id: "org-a", display_name: "Research Org", your_role: "member" }];
  orgEnabled = true;
  const orgAgent = agent({ id: "org-agent", name: "Org specialist", kind: "specialist", owner_id: "org-a", owner_kind: "org" });
  const otherAgent = agent({ id: "other-agent", name: "Other org specialist", kind: "specialist", owner_id: "org-b", owner_kind: "org" });
  const onCreated = vi.fn();
  const user = userEvent.setup();
  render(<QueryClientProvider client={client}><NewGroupDialog agents={[...AGENTS, orgAgent, otherAgent, { ...orgAgent, id: "denied", name: "Restricted specialist", can_use: false, can_maintain: true }]} onClose={vi.fn()} onCreated={onCreated} /></QueryClientProvider>);
  await user.click(screen.getByRole("combobox", { name: "Ownership" }));
  await user.click(screen.getByRole("option", { name: "Research Org" }));
  const agents = screen.getByRole("list", { name: "Agents" });
  expect(within(agents).queryByText("NyxBot")).not.toBeInTheDocument();
  expect(within(agents).queryByText("Restricted specialist")).not.toBeInTheDocument();
  expect(within(agents).queryByText("Other org specialist")).not.toBeInTheDocument();
  await user.click(within(agents).getByRole("checkbox"));
  const participants = screen.getByRole("list", { name: "Participants" });
  expect(within(participants).queryByText("Viewer")).not.toBeInTheDocument();
  expect(within(participants).queryByText("Revoked")).not.toBeInTheDocument();
  await user.click(within(participants).getByRole("checkbox", { name: "Blair" }));
  await user.type(screen.getByLabelText("Name"), "Org group");
  await user.click(screen.getByRole("button", { name: "Create crew" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalled());
  expect(requests.find((r) => r.method === "POST")?.body).toEqual({ name: "Org group", org: "org-a", member_agent_ids: ["org-agent"], participant_user_ids: ["owner", "blair"] });
});

it("closes an untouched crew window without asking to discard, also when the agents arrive late", async () => {
  const user = userEvent.setup();
  const onClose = vi.fn();
  const ui = (agents: AssistantAgent[]) => (
    <QueryClientProvider client={client}><NewGroupDialog agents={agents} onClose={onClose} onCreated={vi.fn()} /></QueryClientProvider>
  );
  const view = render(ui([]));
  const name = screen.getByRole("textbox", { name: "Name" });
  await user.type(name, "L");
  view.rerender(ui(AGENTS));
  expect(screen.getByRole("checkbox", { name: /NyxBot/ })).toBeChecked();
  expect(name).toHaveValue("L");
  await user.clear(name);
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog", { name: "Discard unsaved changes?" })).not.toBeInTheDocument();
  expect(onClose).toHaveBeenCalledOnce();
});

it("chooses NyxBot again and can create the crew after inviting people is switched on and off", async () => {
  collaborationAvailable = true;
  const user = userEvent.setup();
  render(<QueryClientProvider client={client}><NewGroupDialog agents={AGENTS} onClose={vi.fn()} onCreated={vi.fn()} /></QueryClientProvider>);
  await user.type(screen.getByRole("textbox", { name: "Name" }), "Launch crew");
  const invite = screen.getByRole("switch", { name: "Invite other people" });
  await user.click(invite);
  expect(screen.queryByRole("checkbox", { name: /NyxBot/ })).not.toBeInTheDocument();
  await user.click(invite);
  expect(screen.getByRole("checkbox", { name: /NyxBot/ })).toBeChecked();
  expect(screen.getByRole("textbox", { name: "Name" })).toHaveValue("Launch crew");
  await waitFor(() => expect(screen.getByRole("button", { name: "Create crew" })).toBeEnabled());
});

it("can create the crew when the agents arrive after its name was typed", async () => {
  const user = userEvent.setup();
  const ui = (agents: AssistantAgent[]) => (
    <QueryClientProvider client={client}><NewGroupDialog agents={agents} onClose={vi.fn()} onCreated={vi.fn()} /></QueryClientProvider>
  );
  const view = render(ui([]));
  await user.type(screen.getByRole("textbox", { name: "Name" }), "Launch crew");
  view.rerender(ui(AGENTS));
  expect(screen.getByRole("checkbox", { name: /NyxBot/ })).toBeChecked();
  expect(screen.getByRole("textbox", { name: "Name" })).toHaveValue("Launch crew");
  await waitFor(() => expect(screen.getByRole("button", { name: "Create crew" })).toBeEnabled());
});

const JUNIPER = { id: "org-juniper", display_name: "Juniper", your_role: "member" };
const QUARTZ = { id: "org-quartz", display_name: "Quartz", your_role: "admin" };
const VIEWED = { id: "org-viewed", display_name: "Viewed", your_role: "viewer" };
const orgSpecialist = (name: string, owner_id: string) =>
  agent({ id: name, name, kind: "specialist", owner_id, owner_kind: "org" });

function renderOrgCrew(agents: AssistantAgent[]) {
  const onCreated = vi.fn();
  const ui = () => (
    <QueryClientProvider client={client}>
      <NewGroupDialog owner="org" agents={[...AGENTS, ...agents]} onClose={vi.fn()} onCreated={onCreated} />
    </QueryClientProvider>
  );
  const view = render(ui());
  return { onCreated, rerender: () => view.rerender(ui()) };
}

it("starts an organization crew on the only organization the person can write to", async () => {
  orgs = [VIEWED, JUNIPER];
  orgEnabled = true;
  const user = userEvent.setup();
  const { onCreated } = renderOrgCrew([orgSpecialist("juniper-writer", JUNIPER.id), orgSpecialist("viewed-writer", VIEWED.id)]);
  expect(screen.getByRole("combobox", { name: "Ownership" })).toHaveTextContent("Juniper");
  const agents = screen.getByRole("list", { name: "Agents" });
  expect(within(agents).getAllByRole("checkbox")).toHaveLength(1);
  await user.click(within(agents).getByRole("checkbox", { name: /juniper-writer/ }));
  await user.type(screen.getByLabelText("Name"), "Juniper crew");
  await user.click(screen.getByRole("button", { name: "Create crew" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalled());
  expect(requests.find((r) => r.method === "POST")?.body).toEqual({
    name: "Juniper crew", org: JUNIPER.id, member_agent_ids: ["juniper-writer"], participant_user_ids: ["owner"],
  });
});

it("asks which organization owns the crew, and never makes a personal one meanwhile", async () => {
  orgs = [JUNIPER, QUARTZ, VIEWED];
  orgEnabled = true;
  const user = userEvent.setup();
  const { onCreated } = renderOrgCrew([orgSpecialist("juniper-writer", JUNIPER.id), orgSpecialist("quartz-writer", QUARTZ.id)]);
  const ownership = screen.getByRole("combobox", { name: "Ownership" });
  expect(ownership).toHaveTextContent("Choose an organization");
  expect(ownership).toHaveAccessibleDescription("Choose the organization that owns this crew. Its agents and people show next.");
  expect(screen.queryByRole("list", { name: "Agents" })).not.toBeInTheDocument();
  await user.type(screen.getByLabelText("Name"), "Quartz crew{Enter}");
  expect(screen.getByRole("button", { name: "Create crew" })).toBeDisabled();
  expect(requests.some((r) => r.method === "POST")).toBe(false);

  await user.click(ownership);
  expect(screen.getAllByRole("option").map((option) => option.textContent)).toEqual(["Juniper", "Quartz"]);
  await user.click(screen.getByRole("option", { name: "Quartz" }));
  const agents = screen.getByRole("list", { name: "Agents" });
  expect(within(agents).queryByText("juniper-writer")).not.toBeInTheDocument();
  await user.click(within(agents).getByRole("checkbox", { name: /quartz-writer/ }));
  await user.click(screen.getByRole("button", { name: "Create crew" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalled());
  expect(requests.filter((r) => r.method === "POST").map((r) => r.body)).toEqual([{
    name: "Quartz crew", org: QUARTZ.id, member_agent_ids: ["quartz-writer"], participant_user_ids: ["owner"],
  }]);
});

it("holds an organization crew until the organizations are known and the feature is on", async () => {
  const user = userEvent.setup();
  const { rerender } = renderOrgCrew([orgSpecialist("juniper-writer", JUNIPER.id)]);
  await user.type(screen.getByLabelText("Name"), "Early crew{Enter}");
  expect(requests.some((r) => r.method === "POST")).toBe(false);
  orgs = [JUNIPER];
  rerender();
  expect(screen.getByRole("combobox", { name: "Ownership" })).toHaveTextContent("Choose an organization");
  orgEnabled = true;
  rerender();
  expect(screen.getByRole("combobox", { name: "Ownership" })).toHaveTextContent("Juniper");
  expect(screen.getByLabelText("Name")).toHaveValue("Early crew");
});

it("lets a participant leave but never edit or delete the organization group", async () => {
  const onDeleted = vi.fn();
  const group = { ...GROUP, owner: { type: "org" as const, id: "org-a", name: "Research Org" }, participants: [{ id: "owner", display_name: "Owner" }], your_role: "participant" as const };
  render(<QueryClientProvider client={client}><GroupSettingsDialog group={group} agents={AGENTS} open onOpenChange={vi.fn()} onDeleted={onDeleted} /></QueryClientProvider>);
  expect(screen.getByLabelText("Name")).toBeDisabled();
  expect(
    screen.queryByRole("button", { name: "Save" }),
  ).toBeDisabled();
  expect(screen.queryByRole("button", { name: "Delete group" })).not.toBeInTheDocument();
  expect(screen.getByText(/The creator or a participating Admin must remain/)).toHaveTextContent("Leaving as the last participant deletes the group.");
  expect(screen.getByText(/Wait for your running turns/)).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Leave group" }));
  await waitFor(() => expect(onDeleted).toHaveBeenCalled());
  expect(requests.find((r) => r.method === "PATCH")?.body).toEqual({ leave: true });
});

it("keeps org creation disabled until the rollout flag is enabled", async () => {
  orgs = [{ id: "org-a", display_name: "Research Org", your_role: "member" }];
  render(<QueryClientProvider client={client}><NewGroupDialog agents={AGENTS} onClose={vi.fn()} onCreated={vi.fn()} /></QueryClientProvider>);
  expect(screen.getByText("Organization groups are not enabled yet.")).toBeInTheDocument();
  await userEvent.click(screen.getByRole("combobox", { name: "Ownership" }));
  expect(screen.getByRole("option", { name: "Research Org" })).toHaveAttribute("aria-disabled", "true");
});

it("preserves organization agents as choices in personal groups", () => {
  const orgAgent = agent({ id: "org-agent", name: "Org specialist", kind: "specialist", owner_id: "org-a", owner_kind: "org" });
  render(<QueryClientProvider client={client}><NewGroupDialog agents={[...AGENTS, orgAgent]} onClose={vi.fn()} onCreated={vi.fn()} /></QueryClientProvider>);
  expect(within(screen.getByRole("list", { name: "Agents" })).getByText("Org specialist")).toBeInTheDocument();
});

it("offers eligible shared agents in personal crew settings and marks lost access unavailable", () => {
  const shared = agent({ id: "shared", kind: "specialist", name: "Shared researcher", share_role: "user", owner_name: "Publisher", can_use: true });
  const unavailable = agent({ id: "revoked", kind: "specialist", name: "Revoked", share_role: "user", can_use: true }); // stale agent-list cache
  const group = { ...GROUP, members: [...GROUP.members, { id: "revoked", name: "Revoked", kind: "specialist" as const, destroyed: false, working: false, unavailable: true }] };
  render(<QueryClientProvider client={client}><GroupSettingsDialog group={group} agents={[...AGENTS, shared, unavailable]} open onOpenChange={vi.fn()} onDeleted={vi.fn()} /></QueryClientProvider>);
  expect(screen.getByText(/Shared agent · Publisher/)).toBeVisible();
  expect(screen.getByRole("checkbox", { name: /Shared researcher/ })).toBeEnabled();
  expect(screen.getByRole("checkbox", { name: /Revoked/ })).toBeDisabled();
});
