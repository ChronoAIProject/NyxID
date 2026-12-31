import { OverlayLayer } from "@/components/ui/overlay-layer";
import { ASSISTANT_OVERLAY_BASE } from "@/lib/overlay-layer";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useAuthStore } from "@/stores/auth-store";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { nyxBotApi } from "@/lib/assistant/nyxbot-api";
import { NewAgentDialog } from "./nyxbot-agent-forms";

vi.mock("@tanstack/react-router", () => ({
  useRouter: () => undefined,
  Link: ({ to, children }: { to: string; children: React.ReactNode }) => <a href={to}>{children}</a>,
}));

vi.mock("@/hooks/use-agent-grant-services", () => ({
  useAgentGrantServices: () => ({
    isPending: false,
    data: [
      { slug: "github", label: "GitHub", executable: true },
      { slug: "slack", label: "Slack", executable: true },
    ],
  }),
}));

const retryNodes = vi.fn();
let nodeError: Error | undefined;
vi.mock("@/hooks/use-nodes", () => ({ useNodes: () => ({ data: [{ id: "machine-1", name: "Workspace VM", is_connected: true, machine: { shell: true } }], error: nodeError, isFetching: false, refetch: retryNodes }) }));
vi.mock("@/hooks/use-saved-logins", () => ({ useSavedLogins: () => ({ data: [{ id: "login-1", label: "GitHub website", allowed_origins: ["https://github.com"], username_hint: "developer", confirm_each_sign_in: true }] }) }));
vi.mock("@/hooks/use-platform-models", () => ({ usePlatformModels: () => ({ data: { pages: [{ models: [] }] } }) }));

const openLimitPanel = vi.fn();
vi.mock("@/hooks/use-account-panel", () => ({useAccountPanel:() => ({open:openLimitPanel})}));
let listedAgents: Record<string,unknown>[] = [];
let personalLimit = 8;
let orgLimit: {org_id:string;name:string;slug:string;role:"admin"|"member";can_edit:boolean;live_specialists:number;max_live_subagents:number} | undefined;
let orgEnabled = false;
vi.mock("@/hooks/use-feature-flag", () => ({ useFeature: () => orgEnabled }));
vi.mock("@/hooks/use-orgs", () => ({
  useOrgs: () => ({
    data: [
      {
        id: "org-team",
        slug: "team",
        display_name: "Team",
        your_role: "member",
      },
      {
        id: "org-viewer",
        slug: "view",
        display_name: "View only",
        your_role: "viewer",
      },
    ],
  }),
}));

const home = `nyxa-${"d".repeat(32)}`;
let posts: unknown[];
let respond: () => Response;
let client: QueryClient;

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
    created_at: "2026-09-28T00:00:00Z",
  });
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  posts = [];
  orgEnabled = false;
  personalLimit = 8;
  listedAgents = [];
  orgLimit = undefined;
  openLimitPanel.mockClear();
  retryNodes.mockClear();
  nodeError = undefined;
  respond = () =>
    new Response(JSON.stringify({ id: "agent-new", name: "researcher", home_conversation_id: home }), {
      status: 201,
    });
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (endpoint === "/assistant/nyxagent/agents" && init.method === "POST") {
      posts.push(JSON.parse(String(init.body)));
      return respond();
    }
    if (endpoint === "/assistant/nyxagent/settings/organizations") return new Response(JSON.stringify({organizations:orgLimit ? [orgLimit] : [],max_live_subagents_limit:32}));
    return new Response(JSON.stringify({ agents: listedAgents, limits: {skip_destructive_confirmation:false,max_live_subagents:personalLimit,max_concurrent_subagent_turns:3,max_live_subagents_limit:32,max_concurrent_subagent_turns_limit:8} }));
  };
});

afterEach(() => {
  cleanup();
  client.clear();
  vi.restoreAllMocks();
  globalThis.__nyxidAssistantHttpMock = undefined;
  useAuthStore.getState().setUser(null);
});

function renderDialog(owner: "personal" | "org" = "personal") {
  const onCreated = vi.fn();
  const onClose = vi.fn();
  render(
    <QueryClientProvider client={client}>
      <OverlayLayer layer={ASSISTANT_OVERLAY_BASE}><NewAgentDialog owner={owner} onClose={onClose} onCreated={onCreated} /></OverlayLayer>
    </QueryClientProvider>,
  );
  return { onCreated, onClose, user: userEvent.setup() };
}

const personalModel = "nyxid/own-example";

function offerModels(model: string) {
  orgEnabled = true;
  listedAgents = [{ id: "parent", kind: "nyxbot", name: "NyxBot", status: "idle",
    created_at: "2026-09-28T00:00:00Z", last_active_at: "2026-09-28T00:00:00Z", model }];
  vi.spyOn(nyxBotApi, "models").mockResolvedValue([
    { id: "nyxagent/chat", label: "Default model", available: true, default_reasoning_effort: "medium", supported_reasoning_efforts: ["medium", "none"] },
    { id: "nyxid/example", label: "Platform example", available: true },
  ]);
  vi.spyOn(nyxBotApi, "platformModels").mockResolvedValue({
    models: [], next_after: null, own_key_providers: [{
      slug: null, name: "", protocol: null, connections: [{
        id: "exact-id", label: "My endpoint", granted: true, declaration: null,
        models: [{ id: personalModel, name: "Personal example" }],
      }],
    }],
  });
  vi.spyOn(nyxBotApi, "updateAgent").mockResolvedValue(undefined);
  vi.spyOn(nyxBotApi, "changeModel").mockResolvedValue({} as Awaited<ReturnType<typeof nyxBotApi.changeModel>>);
}

it("saves the selected effort for both the specialist and its first thread", async () => {
  offerModels("nyxagent/chat");
  const { user, onCreated } = renderDialog();
  await user.click(await screen.findByRole("combobox", { name: "Reasoning" }));
  await user.click(await screen.findByRole("option", { name: "None" }));
  await user.type(screen.getByRole("textbox", { name: "Name" }), "Scout");
  await user.type(screen.getByRole("textbox", { name: "What should it do?" }), "Find news");
  await user.click(screen.getByRole("button", { name: "Create Scout" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalledOnce());
  expect(nyxBotApi.updateAgent).toHaveBeenCalledWith("agent-new", { model: "nyxagent/chat", reasoning_effort: "none" }, expect.any(Function));
  expect(nyxBotApi.changeModel).toHaveBeenCalledWith(home, "nyxagent/chat", "none");
});

it("preselects NyxBot's personal model and grants exactly its connection", async () => {
  offerModels(personalModel);
  const { user, onCreated } = renderDialog();
  const picker = await screen.findByRole("combobox", { name: "Model" });
  await waitFor(() => expect(picker).toHaveTextContent("Personal example"));
  const grant = screen.getByRole("checkbox", { name: "My endpoint" });
  expect(grant).toBeChecked();
  expect(grant).toBeDisabled();
  await user.type(screen.getByRole("textbox", { name: "Name" }), "Scout");
  await user.type(screen.getByRole("textbox", { name: "What should it do?" }), "Find news");
  await user.click(screen.getByRole("button", { name: "Create Scout" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalledOnce());
  expect(posts).toEqual([expect.objectContaining({ services: ["exact-id"] })]);
});

it("offers setup, saves the platform pick for the agent and home, and retries without another create", async () => {
  offerModels("nyxagent/chat");
  vi.mocked(nyxBotApi.updateAgent).mockRejectedValueOnce(new Error("Unavailable"));
  const { user, onCreated } = renderDialog();
  const picker = await screen.findByRole("combobox", { name: "Model" });
  expect(picker).toHaveTextContent("Default model");
  await user.click(screen.getByRole("button", { name: "Connect your key" }));
  expect(await screen.findByText("Add endpoint")).toBeVisible();
  await user.keyboard("{Escape}");
  await user.click(picker);
  expect(await screen.findByRole("option", { name: /Personal example/ })).toBeVisible();
  await user.click(screen.getByRole("option", { name: /Platform example/ }));
  await user.type(screen.getByRole("textbox", { name: "Name" }), "Scout");
  await user.type(screen.getByRole("textbox", { name: "What should it do?" }), "Find news");
  await user.click(screen.getByRole("button", { name: "Create Scout" }));
  await user.click(await screen.findByRole("button", { name: "Retry" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalledOnce());
  expect(posts).toEqual([expect.objectContaining({ services: ["nyxid/example"] })]);
  expect(nyxBotApi.updateAgent).toHaveBeenCalledWith("agent-new", { model: "nyxid/example" }, expect.any(Function));
  expect(nyxBotApi.changeModel).toHaveBeenCalledWith(home, "nyxid/example");
});

it("hides personal model selection for an organization", async () => {
  offerModels(personalModel);
  const { user } = renderDialog();
  await screen.findByRole("combobox", { name: "Model" });
  await user.click(screen.getByText("My organization"));
  expect(screen.queryByRole("combobox", { name: "Model" })).toBeNull();
});

it("drops only the model grant when switching back to NyxID", async () => {
  offerModels(personalModel);
  const { user, onCreated } = renderDialog();
  await user.click(await screen.findByRole("checkbox", { name: "GitHub" }));
  await user.click(await screen.findByRole("combobox", { name: "Model" }));
  await user.click(await screen.findByRole("option", { name: /Default model/ }));
  await user.type(screen.getByRole("textbox", { name: "Name" }), "Scout");
  await user.type(screen.getByRole("textbox", { name: "What should it do?" }), "Find news");
  await user.click(screen.getByRole("button", { name: "Create Scout" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalledOnce());
  expect(posts).toEqual([expect.objectContaining({ services: ["github"] })]);
  expect(nyxBotApi.changeModel).toHaveBeenCalledWith(home, "nyxagent/chat");
});

it.each(["personal", "org"] as const)("closes an untouched %s window without asking to discard", async (owner) => {
  orgEnabled = true;
  orgLimit = { org_id: "org-team", name: "Team", slug: "team", role: "member", can_edit: false, live_specialists: 1, max_live_subagents: 8 };
  const { onClose, user } = renderDialog(owner);
  expect(await screen.findByText(/^Live specialists/)).toBeInTheDocument();
  // Trying a name and taking it back leaves the window as it opened.
  const name = screen.getByRole("textbox", { name: "Name" });
  await user.type(name, "L");
  await user.clear(name);
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog", { name: "Discard unsaved changes?" })).not.toBeInTheDocument();
  expect(onClose).toHaveBeenCalledOnce();
});

it("describes a specialist as handling direct work itself, never as handing it to NyxBot", async () => {
  render(
    <QueryClientProvider client={client}>
      <NewAgentDialog onClose={vi.fn()} onCreated={vi.fn()} />
    </QueryClientProvider>,
  );
  const dialog = await screen.findByRole("dialog", { name: "New agent" });
  expect(screen.queryByRole("combobox", { name: "Model" })).toBeNull();
  expect(dialog).toHaveTextContent(
    "A helper with its own job. It only uses the apps you pick here.",
  );
  expect(dialog).not.toHaveTextContent(/asks? NyxBot|ask NyxBot for access/);
});

it("creates a specialist with its role, services and account read, then opens its home thread", async () => {
  const { onCreated, user } = renderDialog();
  const dialog = screen.getByRole("dialog", { name: "New agent" });
  expect(
    within(dialog).queryByRole("button", { name: "Create agent" }),
  ).toBeDisabled();
  // Only connected, active services are offered.
  const services = within(dialog).getByRole("group", { name: "Apps it can use" });
  expect(services).not.toHaveTextContent("Old API");
  await user.type(within(dialog).getByRole("textbox", { name: "Name" }), "Researcher");
  expect(within(dialog).getByRole("textbox", { name: "Name" })).toHaveValue("Researcher");
  expect(within(dialog).getByText("@researcher · how you mention it in a chat")).toBeVisible();
  await user.type(within(dialog).getByRole("textbox", { name: "What should it do?" }), "Finds urgent issues");
  await user.click(within(services).getByRole("checkbox", { name: /GitHub/ }));
  await user.click(within(dialog).getByRole("switch", { name: "Let it read my account" }));
  const create = within(dialog).getByRole("button", { name: /^Create / });
  expect(create).toBeEnabled();
  await user.click(create);
  await waitFor(() =>
    expect(onCreated).toHaveBeenCalledWith(
      expect.objectContaining({ id: "agent-new", home_conversation_id: home }),
    ),
  );
  expect(posts).toEqual([
    {
      name: "researcher",
      display_name: "Researcher",
      description: "Finds urgent issues",
      services: ["github"],
      account_read: true,
    },
  ]);
});

it("sends an optional display name and persona", async () => {
  const { onCreated, user } = renderDialog();
  const dialog = screen.getByRole("dialog", { name: "New agent" });
  await user.type(within(dialog).getByRole("textbox", { name: "Name" }), "Luna");
  await user.click(within(dialog).getByRole("button", { name: "More options" }));
  const handle = within(dialog).getByRole("textbox", { name: "Handle" });
  await user.clear(handle);
  await user.type(handle, "writer");
  await user.type(within(dialog).getByRole("textbox", { name: "What should it do?" }), "Drafts notes");
  const persona = within(dialog).getByRole("textbox", { name: /How it talks/ });
  expect(persona).toHaveAttribute("placeholder", "e.g. warm, concise, uses emoji sparingly");
  await user.type(persona, "Warm, concise.");
  await user.click(within(dialog).getByRole("button", { name: /^Create / }));
  await waitFor(() => expect(onCreated).toHaveBeenCalled());
  expect(posts).toEqual([
    {
      name: "writer",
      display_name: "Luna",
      description: "Drafts notes",
      persona: "Warm, concise.",
      services: [],
      account_read: false,
    },
  ]);
});

it("rejects an invalid name before calling the server and shows server refusals", async () => {
  const { onCreated, user } = renderDialog();
  const dialog = screen.getByRole("dialog", { name: "New agent" });
  await user.click(within(dialog).getByRole("button", { name: "More options" }));
  await user.type(within(dialog).getByRole("textbox", { name: "Handle" }), "-bad");
  await user.type(within(dialog).getByRole("textbox", { name: "What should it do?" }), "Anything");
  expect(within(dialog).getByRole("button", { name: /^Create / })).toBeDisabled();
  expect(await within(dialog).findByText(/Use 1 to 32 lowercase letters/)).toBeVisible();
  expect(posts).toEqual([]);

  respond = () =>
    new Response(JSON.stringify({ error: "conflict", message: "A live agent already uses that name" }), {
      status: 409,
    });
  const name = within(dialog).getByRole("textbox", { name: "Handle" });
  await user.clear(name);
  await user.type(name, "writer");
  await user.click(within(dialog).getByRole("button", { name: /^Create / }));
  expect(await within(dialog).findByRole("alert")).toHaveTextContent(
    "A live agent already uses that name",
  );
  expect(onCreated).not.toHaveBeenCalled();
});

it("includes selected machines and saved logins when creating the specialist", async () => {
  const { onCreated, user } = renderDialog();
  await user.type(screen.getByRole("textbox", { name: "Name" }), "developer");
  await user.type(screen.getByRole("textbox", { name: "What should it do?" }), "Fixes code");
  await user.click(screen.getByRole("button", { name: "More options" }));
  expect(screen.getByText("Connected")).toBeVisible();
  expect(screen.getByText("https://github.com · developer · Confirms each sign-in")).toBeVisible();
  await user.click(screen.getByRole("checkbox", { name: /Workspace VM/ }));
  await user.click(screen.getByRole("checkbox", { name: /^GitHub website/ }));
  await user.click(screen.getByRole("button", { name: /^Create / }));
  await waitFor(() => expect(onCreated).toHaveBeenCalled());
  expect(posts[0]).toMatchObject({ machines: ["machine-1"], logins: ["login-1"] });
});

it("gates org creation and offers Member organizations with org-only resource controls", async () => {
  orgEnabled = true;
  const { user, onCreated } = renderDialog();
  await user.click(screen.getByRole("button", { name: "My organization" }));
  await user.click(screen.getByRole("combobox", { name: "Organization" }));
  expect(
    screen.queryByRole("option", { name: "View only" }),
  ).not.toBeInTheDocument();
  await user.click(screen.getByRole("option", { name: "Team" }));
  expect(
    screen.queryByRole("switch", { name: "Let it read my account" }),
  ).not.toBeInTheDocument();
  expect(
    screen.queryByRole("checkbox", { name: /GitHub/ }),
  ).not.toBeInTheDocument();
  expect(
    screen.queryByRole("checkbox", { name: /Workspace VM/ }),
  ).not.toBeInTheDocument();
  await user.type(screen.getByRole("textbox", { name: "Name" }), "researcher");
  await user.type(
    screen.getByRole("textbox", { name: "What should it do?" }),
    "Research public topics",
  );
  await user.click(screen.getByRole("button", { name: /^Create / }));
  await waitFor(() => expect(onCreated).toHaveBeenCalled());
  expect(posts[0]).toMatchObject({
    org: "org-team",
    account_read: false,
    services: [],
  });
});

it("starts on the first writable organization when opened for an organization agent", async () => {
  orgEnabled = true;
  const onCreated = vi.fn();
  render(
    <QueryClientProvider client={client}>
      <OverlayLayer layer={ASSISTANT_OVERLAY_BASE}>
        <NewAgentDialog owner="org" onClose={vi.fn()} onCreated={onCreated} />
      </OverlayLayer>
    </QueryClientProvider>,
  );
  const user = userEvent.setup();
  expect(screen.getByRole("combobox", { name: "Organization" })).toHaveTextContent("Team");
  await user.type(screen.getByRole("textbox", { name: "Name" }), "researcher");
  await user.type(screen.getByRole("textbox", { name: "What should it do?" }), "Research public topics");
  await user.click(screen.getByRole("button", { name: /^Create / }));
  await waitFor(() => expect(onCreated).toHaveBeenCalled());
  expect(posts[0]).toMatchObject({ org: "org-team" });
});

it("hides organization selection while rollout is disabled", () => {
  renderDialog();
  expect(
    screen.queryByRole("combobox", { name: "Organization" }),
  ).not.toBeInTheDocument();
  expect(
    screen.getByText(/Organization agents are not enabled yet/),
  ).toBeVisible();
});

it("opens Ownership above the assistant dialog and preserves keyboard selection", async () => {
  orgEnabled = true;
  const { user } = renderDialog();
  const dialog = screen.getByRole("dialog", { name: "New agent" });
  expect(dialog).toHaveStyle({ zIndex: "90" });
  await user.click(screen.getByRole("button", { name: "My organization" }));
  await user.click(screen.getByRole("combobox", { name: "Organization" }));
  const menu = screen.getByRole("listbox");
  expect(menu).toHaveStyle({ zIndex: "100" });
  expect(dialog).not.toContainElement(menu);
  await user.click(screen.getByRole("option", { name: "Team" }));
  expect(screen.getByRole("combobox", { name: "Organization" })).toHaveTextContent("Team");
});

it.each([true,false])("prevents organization creation at capacity and offers the appropriate limit action (admin=%s)", async (admin) => {
  orgEnabled = true;
  orgLimit = {org_id:"org-team",name:"Team",slug:"team",role:admin ? "admin" : "member",can_edit:admin,live_specialists:8,max_live_subagents:8};
  const {user,onClose} = renderDialog("org");
  expect(await screen.findByText("Live specialists: 8 of 8")).toBeVisible();
  await user.type(screen.getByRole("textbox",{name:"Name"}),"researcher");
  await user.type(screen.getByRole("textbox",{name:"What should it do?"}),"Research");
  expect(screen.getByRole("button",{name:"Create researcher"})).toBeDisabled();
  if (admin) {
    await user.click(screen.getByRole("button",{name:"Change limit"}));
    expect(onClose).not.toHaveBeenCalled();
    expect(openLimitPanel).toHaveBeenCalledWith("nyxbot",{panelTab:"tasks/organizations"},expect.any(HTMLElement));
  } else {
    expect(screen.getByText("Ask an organization admin to raise it.")).toBeVisible();
    expect(screen.queryByRole("button",{name:"Change limit"})).not.toBeInTheDocument();
  }
  expect(posts).toEqual([]);
});
it("prevents personal creation at capacity and opens personal NyxBot settings", async () => {
  personalLimit = 0;
  const {user,onClose} = renderDialog();
  expect(await screen.findByText("Live specialists: 0 of 0")).toBeVisible();
  expect(screen.queryByRole("heading",{name:"Live specialists"})).not.toBeInTheDocument();
  expect(screen.getByRole("button",{name:"Change limit"})).toHaveClass("px-0", "h-auto");
  await user.type(screen.getByRole("textbox",{name:"Name"}),"researcher");
  await user.type(screen.getByRole("textbox",{name:"What should it do?"}),"Research");
  expect(screen.getByRole("button",{name:"Create researcher"})).toBeDisabled();
  await user.click(screen.getByRole("button",{name:"Change limit"}));
  expect(onClose).not.toHaveBeenCalled();
  expect(openLimitPanel).toHaveBeenCalledWith("nyxbot",{panelTab:"tasks"},expect.any(HTMLElement));
  expect(posts).toEqual([]);
});

it("excludes shared, organization and destroyed specialists from personal capacity",async () => {
  personalLimit=1;
  const base={kind:"specialist",name:"helper",description:"Helper",created_by:"user",status:"idle",services:[],account_read:false,pending_requests:[],last_reply:null,home_conversation_id:null,memory_count:0,created_at:"2026-09-28T00:00:00Z",last_active_at:"2026-09-28T00:00:00Z",destroyed_at:null,pending_acknowledgements:0,channels:[]};
  listedAgents=[
    {...base,id:"shared",share_role:"user",owner_kind:"person"},
    {...base,id:"org",owner_kind:"org",owner_id:"org-team"},
    {...base,id:"destroyed",status:"destroyed",destroyed_at:"2026-09-28T00:00:00Z"},
  ];
  const {user}=renderDialog();
  expect(await screen.findByText("Live specialists: 0 of 1")).toBeVisible();
  await user.type(screen.getByRole("textbox",{name:"Name"}),"researcher");
  await user.type(screen.getByRole("textbox",{name:"What should it do?"}),"Research");
  expect(screen.getByRole("button",{name:"Create researcher"})).toBeEnabled();
});

it.each([
  {change:"a lowered cap",cachedLive:1,cachedCap:2,live:1,cap:1,atCap:true},
  {change:"a raised cap",cachedLive:1,cachedCap:1,live:1,cap:2,atCap:false},
  {change:"a specialist destroyed elsewhere",cachedLive:2,cachedCap:2,live:1,cap:2,atCap:false},
])("refreshes cached organization capacity after $change",async ({cachedLive,cachedCap,live,cap,atCap}) => {
  client.setDefaultOptions({queries:{retry:false,staleTime:60_000}});
  orgEnabled=true;
  orgLimit={org_id:"org-team",name:"Team",slug:"team",role:"admin",can_edit:true,live_specialists:live,max_live_subagents:cap};
  client.setQueryData(nyxBotQueryKeys.orgLimits("owner"),{
    organizations:[{...orgLimit,live_specialists:cachedLive,max_live_subagents:cachedCap}],max_live_subagents_limit:32,
  });
  const read=vi.spyOn(nyxBotApi,"organizationLimits");
  const {user}=renderDialog("org");
  await user.type(screen.getByRole("textbox",{name:"Name"}),"researcher");
  await user.type(screen.getByRole("textbox",{name:"What should it do?"}),"Research");
  expect(await screen.findByText(`Live specialists: ${live} of ${cap}`)).toBeVisible();
  expect(read).toHaveBeenCalledOnce();
  const create=screen.getByRole("button",{name:"Create researcher"});
  if (atCap) expect(create).toBeDisabled();
  else expect(create).toBeEnabled();
});

it.each([
  {cachedCap:2,cap:0,atCap:true},
  {cachedCap:0,cap:2,atCap:false},
])("refetches personal capacity on opening despite a fresh cache ($cachedCap to $cap)",async ({cachedCap,cap,atCap}) => {
  client.setDefaultOptions({queries:{retry:false,staleTime:60_000}});
  personalLimit=cap;
  client.setQueryData(nyxBotQueryKeys.agents("owner"),{agents:[],limits:{
    skip_destructive_confirmation:false,max_live_subagents:cachedCap,max_concurrent_subagent_turns:3,
    max_live_subagents_limit:32,max_concurrent_subagent_turns_limit:8,
  }});
  const read=vi.spyOn(nyxBotApi,"agents");
  const {user}=renderDialog();
  await user.type(screen.getByRole("textbox",{name:"Name"}),"researcher");
  await user.type(screen.getByRole("textbox",{name:"What should it do?"}),"Research");
  expect(await screen.findByText(`Live specialists: 0 of ${cap}`)).toBeVisible();
  expect(read).toHaveBeenCalledOnce();
  const create=screen.getByRole("button",{name:"Create researcher"});
  if (atCap) expect(create).toBeDisabled();
  else expect(create).toBeEnabled();
});

it.each(["personal","org"] as const)("refreshes both capacity queries after a 409 create refusal (%s)",async (owner) => {
  client.setDefaultOptions({queries:{retry:false,staleTime:60_000}});
  personalLimit=1;
  orgEnabled=true;
  orgLimit={org_id:"org-team",name:"Team",slug:"team",role:"admin",can_edit:true,live_specialists:0,max_live_subagents:1};
  const refusal="The specialist limit was reached before this request completed.";
  respond=() => {
    personalLimit=0;
    orgLimit={...orgLimit!,live_specialists:1};
    return new Response(JSON.stringify({error:"conflict",error_code:1004,message:refusal}),{status:409});
  };
  const invalidate=vi.spyOn(client,"invalidateQueries");
  const {user,onCreated,onClose}=renderDialog(owner);
  await screen.findByText("Live specialists: 0 of 1");
  await user.type(screen.getByRole("textbox",{name:"Name"}),"researcher");
  await user.type(screen.getByRole("textbox",{name:"What should it do?"}),"Research");
  await user.click(screen.getByRole("button",{name:"Create researcher"}));
  expect(await screen.findByText(refusal)).toBeVisible();
  expect(screen.getByText("The live-specialist limit has been reached. Reuse or destroy a specialist, or raise the limit.")).toBeVisible();
  expect(screen.getByText(owner === "org" ? "Live specialists: 1 of 1" : "Live specialists: 0 of 0")).toBeVisible();
  expect(screen.getByRole("button",{name:"Create researcher"})).toBeDisabled();
  expect(invalidate).toHaveBeenCalledWith({queryKey:nyxBotQueryKeys.agents("owner")});
  expect(invalidate).toHaveBeenCalledWith({queryKey:nyxBotQueryKeys.orgLimits("owner")});
  expect(client.getQueryData(nyxBotQueryKeys.agents("owner"))).toMatchObject({limits:{max_live_subagents:0}});
  expect(client.getQueryData(nyxBotQueryKeys.orgLimits("owner"))).toMatchObject({organizations:[{live_specialists:1}]});
  expect(posts).toHaveLength(1);
  expect(onCreated).not.toHaveBeenCalled();
  expect(onClose).not.toHaveBeenCalled();
});


it("reveals an explicit handle for a non-Latin name and preserves its display name", async () => {
  const { user, onCreated } = renderDialog();
  await user.type(screen.getByRole("textbox", { name: "Name" }), "客服助手");
  const handle = screen.getByRole("textbox", { name: "Handle" });
  expect(handle).toBeVisible();
  await user.type(screen.getByRole("textbox", { name: "What should it do?" }), "Help customers");
  expect(screen.getByRole("button", { name: "Create 客服助手" })).toBeDisabled();
  await user.type(handle, "support");
  await user.click(screen.getByRole("button", { name: "Create 客服助手" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalled());
  expect(posts[0]).toMatchObject({ name: "support", display_name: "客服助手" });
});

it("allows a valid explicit handle without a separate display name", async () => {
  const { user, onCreated } = renderDialog();
  await user.click(screen.getByRole("button", { name: "More options" }));
  await user.type(screen.getByRole("textbox", { name: "Handle" }), "writer");
  await user.type(screen.getByRole("textbox", { name: "What should it do?" }), "Draft notes");
  await user.click(screen.getByRole("button", { name: "Create writer" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalled());
  expect(posts[0]).toEqual({ name: "writer", description: "Draft notes", services: [], account_read: false });
});

it("retains selected machine details and offers retry after inventory refresh fails", async () => {
  nodeError = new Error("fixture network failure");
  const { user } = renderDialog();
  await user.click(screen.getByRole("button", { name: "More options" }));
  expect(screen.getByRole("alert")).toHaveTextContent("Machines could not be loaded. Your selections are kept.");
  await user.click(screen.getByRole("checkbox", { name: /Workspace VM/ }));
  expect(screen.getByRole("checkbox", { name: /Workspace VM/ })).toBeChecked();
  await user.click(screen.getByRole("button", { name: "Retry" }));
  expect(retryNodes).toHaveBeenCalledOnce();
  expect(screen.getByRole("checkbox", { name: /Workspace VM/ })).toBeChecked();
});
