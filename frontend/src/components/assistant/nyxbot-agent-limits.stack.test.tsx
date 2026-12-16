import {act,cleanup,fireEvent,render,screen,waitFor,within} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import {QueryClient,QueryClientProvider} from "@tanstack/react-query";
import {createMemoryHistory,createRootRoute,createRoute,createRouter,RouterProvider} from "@tanstack/react-router";
import {afterEach,beforeEach,expect,it,vi} from "vitest";
import {OverlayLayer} from "@/components/ui/overlay-layer";
import {ASSISTANT_OVERLAY_BASE} from "@/lib/overlay-layer";
import {Popover,PopoverContent,PopoverTrigger} from "@/components/ui/popover";
import {CreditsDeniedHost} from "@/components/billing/credits-denied-host";
import {useCreditsDenialStore} from "@/stores/credits-denial-store";
import {withAccountPanelSearch} from "@/lib/assistant/account-panel-search";
import {FEATURE_FLAG} from "@/lib/feature-flags";
import {useAuthStore} from "@/stores/auth-store";
import {confirmChanges} from "@/test-helpers/confirm-changes";
import {NewAgentDialog} from "./nyxbot-agent-forms";
import {AssistantAccountPanel} from "./assistant-account-panel";

let hasOrganizations=true;
let showNestedPopovers=false;
vi.mock("@/hooks/use-orgs",() => ({
  useOrgs:() => ({data:hasOrganizations ? [{id:"org-team",slug:"team",display_name:"Team",your_role:"admin"}] : []}),
  useOrg:() => ({data:undefined}),
}));
vi.mock("@/hooks/use-agent-grant-services",() => ({useAgentGrantServices:() => ({data:[],isPending:false})}));
vi.mock("@/hooks/use-platform-models",() => ({usePlatformModels:() => ({data:{pages:[]}})}));
vi.mock("./machine-grant-picker",() => ({MachineGrantPicker:() => null,useMachineGrantRows:() => ({rows:[],availableRows:[],pending:false,inventory:{}})}));
vi.mock("./automation-preferences",() => ({AutomationPreferences:() => showNestedPopovers ? <NestedPanelPopovers/> : null}));
vi.mock("./notification-preferences",() => ({NotificationPreferences:() => null}));
vi.mock("./platform-personal-bindings",() => ({PlatformPersonalBindings:() => null}));
vi.mock("./nyxbot-channels",() => ({ChannelBotsManager:() => null}));

let client:QueryClient;
let personalLimit:number;
let orgLimit:number;
let writes:string[];
const json=(body:unknown) => new Response(JSON.stringify(body),{headers:{"content-type":"application/json"}});
const settings=() => ({skip_destructive_confirmation:false,max_live_subagents:personalLimit,max_concurrent_subagent_turns:3,max_live_subagents_limit:32,max_concurrent_subagent_turns_limit:8});
const org=() => ({org_id:"org-team",name:"Team",slug:"team",role:"admin",can_edit:true,live_specialists:0,max_live_subagents:orgLimit});
function NestedPanelPopovers() {
  return <Popover>
    <PopoverTrigger>Panel options</PopoverTrigger>
    <PopoverContent aria-label="Panel options" onInteractOutside={(event) => event.preventDefault()}>
      <Popover>
        <PopoverTrigger>Nested options</PopoverTrigger>
        <PopoverContent aria-label="Nested options" onInteractOutside={(event) => event.preventDefault()}>Nested settings</PopoverContent>
      </Popover>
    </PopoverContent>
  </Popover>;
}
beforeEach(() => {
  hasOrganizations=true;
  showNestedPopovers=false;
  useCreditsDenialStore.getState().reset();
  personalLimit=0;
  orgLimit=0;
  writes=[];
  client=new QueryClient({defaultOptions:{queries:{retry:false}}});
  useAuthStore.getState().setUser({id:"owner",email:"owner@example.com",display_name:"Owner",avatar_url:null,email_verified:true,mfa_enabled:false,is_admin:false,is_active:true,created_at:"2026-09-28T00:00:00Z",capabilities:{enabled_features:[FEATURE_FLAG.NYXAGENT_ENGINE,FEATURE_FLAG.ORG_AGENTS]}});
  useAuthStore.setState({isLoading:false});
  globalThis.__nyxidAssistantHttpMock=({endpoint,init}) => {
    if (endpoint.startsWith("/assistant/nyxagent/agents")) return json({agents:[],limits:settings()});
    if (endpoint === "/assistant/nyxagent/settings/organizations") return json({organizations:hasOrganizations ? [org()] : [],max_live_subagents_limit:32});
    if (endpoint === "/assistant/nyxagent/settings/organizations/org-team" && init.method === "PUT") {
      orgLimit=JSON.parse(String(init.body)).max_live_subagents;
      writes.push(endpoint);
      return json(org());
    }
    if (endpoint === "/assistant/nyxagent/settings") {
      if (init.method === "PUT") {
        personalLimit=JSON.parse(String(init.body)).max_live_subagents;
        writes.push(endpoint);
      }
      return json(settings());
    }
    return json({});
  };
});
afterEach(() => {
  cleanup();
  client.clear();
  globalThis.__nyxidAssistantHttpMock=undefined;
  useAuthStore.getState().setUser(null);
  useCreditsDenialStore.getState().reset();
});

it("keeps credits content and its backdrop above a raised panel and its nested popovers",async () => {
  showNestedPopovers=true;
  const root=createRootRoute();
  const route=createRoute({getParentRoute:() => root,path:"/assistant",validateSearch:withAccountPanelSearch(() => ({})),component:function View() {
    return <OverlayLayer layer={ASSISTANT_OVERLAY_BASE}><NewAgentDialog onClose={vi.fn()} onCreated={vi.fn()}/><AssistantAccountPanel/><CreditsDeniedHost/></OverlayLayer>;
  }});
  const router=createRouter({routeTree:root.addChildren([route]),history:createMemoryHistory({initialEntries:["/assistant"]})});
  render(<QueryClientProvider client={client}><RouterProvider router={router}/></QueryClientProvider>);
  await act(() => router.load());
  const user=userEvent.setup();
  const creation=await screen.findByRole("dialog",{name:"New agent"});
  await user.click(await within(creation).findByRole("button",{name:"Change limit"}));
  const panel=await screen.findByRole("dialog",{name:"Tasks & specialists"});
  expect(panel).toHaveStyle({zIndex:"100"});
  await user.click(await within(panel).findByRole("button",{name:"NyxBot settings"}));
  await user.click(within(panel).getByRole("button",{name:"Automations"}));
  await user.click(await within(panel).findByRole("button",{name:"Panel options"}));
  const options=await screen.findByRole("dialog",{name:"Panel options"});
  await user.click(within(options).getByRole("button",{name:"Nested options"}));
  const nested=await screen.findByRole("dialog",{name:"Nested options"});
  expect(options).toHaveStyle({zIndex:"110"});
  expect(nested).toHaveStyle({zIndex:"120"});
  act(() => useCreditsDenialStore.getState().notify({key:"raised-panel-denial",payer:"self",actorId:"owner"}));
  const credits=await screen.findByRole("dialog",{name:"Not enough credits to continue"});
  const backdrop=document.querySelector<HTMLElement>(`[data-state="open"][style*="z-index: ${Number(credits.style.zIndex)-1}"]`);
  expect(backdrop).toBeInTheDocument();
  expect(backdrop).toHaveClass("bg-black/60");
  expect(nested).toBeInTheDocument();
  for (const surface of [panel,options,nested]) {
    expect(Number(credits.style.zIndex)).toBeGreaterThan(Number(surface.style.zIndex));
    expect(Number(backdrop!.style.zIndex)).toBeGreaterThan(Number(surface.style.zIndex));
  }
  await user.tab();
  expect(credits.contains(document.activeElement)).toBe(true);
  await user.keyboard("{Escape}");
  await waitFor(() => expect(credits).not.toBeInTheDocument());
  expect(panel).toBeInTheDocument();
});

it.each([
  {owner:"personal",orgFeature:false,hasOrgs:false},
  {owner:"personal",orgFeature:true,hasOrgs:false},
  {owner:"personal",orgFeature:true,hasOrgs:true},
  {owner:"org",orgFeature:true,hasOrgs:true},
] as const)("keeps the $owner draft and generic panel description (flag=$orgFeature, organizations=$hasOrgs)",async ({owner,orgFeature,hasOrgs}) => {
  hasOrganizations=hasOrgs;
  if (!orgFeature) useAuthStore.getState().setUser({...useAuthStore.getState().user!,capabilities:{enabled_features:[FEATURE_FLAG.NYXAGENT_ENGINE]}});
  const close=vi.fn();
  const root=createRootRoute();
  const route=createRoute({getParentRoute:() => root,path:"/assistant",validateSearch:withAccountPanelSearch(() => ({})),component:function View() {
    return <OverlayLayer layer={ASSISTANT_OVERLAY_BASE}><NewAgentDialog owner={owner} onClose={close} onCreated={vi.fn()}/><AssistantAccountPanel/></OverlayLayer>;
  }});
  const router=createRouter({routeTree:root.addChildren([route]),history:createMemoryHistory({initialEntries:["/assistant"]})});
  render(<QueryClientProvider client={client}><RouterProvider router={router}/></QueryClientProvider>);
  await act(() => router.load());
  const user=userEvent.setup();
  const creation=await screen.findByRole("dialog",{name:"New agent"});
  const name=within(creation).getByRole("textbox",{name:"Name"});
  const role=within(creation).getByRole("textbox",{name:"What should it do?"});
  await user.type(name,"researcher");
  await user.type(role,"Research public issues");
  const change=await within(creation).findByRole("button",{name:"Change limit"});
  expect(within(creation).getByRole("button",{name:"Create researcher"})).toBeDisabled();
  await user.click(change);
  let panel=await screen.findByRole("dialog",{name:owner === "org" ? "Organization agents" : "Tasks & specialists"});
  expect(screen.queryByRole("dialog",{name:"Discard unsaved changes?"})).not.toBeInTheDocument();
  expect(Number(panel.style.zIndex)).toBeGreaterThan(Number(creation.style.zIndex));
  expect(panel).toHaveAccessibleDescription("Manage permissions, tasks, automations, notifications, and chats for your agents.");
  if (!orgFeature || !hasOrgs) expect(within(panel).queryByRole("heading",{name:"Organization agents"})).not.toBeInTheDocument();
  await waitFor(() => expect(panel.contains(document.activeElement)).toBe(true));
  await user.tab();
  expect(panel.contains(document.activeElement)).toBe(true);
  expect(router.state.location.search).toMatchObject(owner === "org" ? {panel:"nyxbot",panelTab:"tasks/organizations"} : {panel:"nyxbot",panelTab:"tasks"});
  await user.keyboard("{Escape}");
  await waitFor(() => expect(panel).not.toBeInTheDocument());
  await waitFor(() => expect(change).toHaveFocus());
  expect(name).toHaveValue("researcher");
  expect(role).toHaveValue("Research public issues");
  expect(close).not.toHaveBeenCalled();

  await user.click(change);
  panel=await screen.findByRole("dialog",{name:owner === "org" ? "Organization agents" : "Tasks & specialists"});
  const limit=await within(panel).findByRole("spinbutton",{name:owner === "org" ? "Team: Maximum live specialists" : "Live specialists"});
  fireEvent.change(limit,{target:{value:"1"}});
  await user.click(within(panel).getByRole("button",{name:"Save changes"}));
  await confirmChanges();
  await waitFor(() => expect(writes).toEqual([owner === "org" ? "/assistant/nyxagent/settings/organizations/org-team" : "/assistant/nyxagent/settings"]));
  await user.keyboard("{Escape}");
  await waitFor(() => expect(panel).not.toBeInTheDocument());
  await waitFor(() => expect(change).toHaveFocus());
  expect(name).toHaveValue("researcher");
  expect(role).toHaveValue("Research public issues");
  expect(within(creation).getByRole("button",{name:"Create researcher"})).toBeEnabled();
  expect(close).not.toHaveBeenCalled();
});
