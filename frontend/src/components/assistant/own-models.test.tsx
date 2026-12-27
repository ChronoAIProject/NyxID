import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, expect, it, vi } from "vitest";
import type { OwnProvider } from "@/schemas/platform-models";
import { OwnModels } from "./own-models";
import { NextStepCards } from "./onboarding/next-step-cards";

const fake = vi.hoisted(() => ({
  create: vi.fn(), connect: vi.fn(), put: vi.fn(), enabled: true,
  providers: [{slug:"llm-example",name:"Example AI",protocol:"openai_responses",connections:[]},
    {slug:null,name:"",protocol:null,connections:[]}],
}));
vi.mock("@/hooks/use-feature-flag", () => ({useFeature: () => fake.enabled}));
vi.mock("@/hooks/use-nyxbot-agents", () => ({
  useNyxAgentModels: () => ({ownProviders:fake.providers}),
  nyxBotQueryKeys:{models: () => ["models"]},
}));
vi.mock("@/hooks/use-keys", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/hooks/use-keys")>(),
  useCreateKey: () => ({ mutateAsync: fake.create, reset: vi.fn() }),
  useKey: () => ({ isLoading: true }),
}));
vi.mock("@/hooks/use-connect-links", () => ({useCreateAssistantConnectLink:()=>({mutate:fake.connect})}));
vi.mock("@/lib/api-client", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/lib/api-client")>(),
  api: { put: fake.put },
}));
vi.mock("@/components/connect-link/connect-link-content", () => ({ ConnectLinkContent: () => null }));
vi.mock("./onboarding/next-step-connect", () => ({NextStepConnect:()=>null}));
afterEach(() => {cleanup();vi.resetAllMocks();fake.enabled=true;});

function mount(node: React.ReactNode, client = new QueryClient()) {
  render(<QueryClientProvider client={client}>{node}</QueryClientProvider>);
  return userEvent.setup();
}

it.each([
  ["Connect your key", "Connect a service"],
  ["Manage or remove", "Work"],
])("layers %s and its backdrop above the provider list and refreshes on close", async (action, title) => {
  const provider: OwnProvider = {
    slug: "llm-example", name: "Example AI", protocol: "openai_responses",
    connections: [{ id: "conn", label: "Work", granted: true, declaration: null, models: [] }],
  };
  fake.connect.mockImplementationOnce((_, { onSuccess }) => onSuccess("/connect/nyx_clk_test"));
  const client = new QueryClient();
  const refresh = vi.spyOn(client, "invalidateQueries");
  const onClose = vi.fn();
  const user = mount(<OwnModels providers={[provider]} open onClose={onClose} />, client);
  const list = screen.getByRole("dialog", { name: "Use your own key" });
  await user.click(screen.getByRole("button", { name: action }));

  const panel = await screen.findByRole("dialog", { name: title });
  const backdrop = panel.previousElementSibling as HTMLElement;
  expect(backdrop).toHaveAttribute("data-state", "open");
  expect(Number(backdrop.style.zIndex)).toBeGreaterThan(Number(list.style.zIndex));
  expect(Number(panel.style.zIndex)).toBeGreaterThan(Number(backdrop.style.zIndex));

  await user.keyboard("{Escape}");
  expect(onClose).not.toHaveBeenCalled();
  expect(screen.getByRole("dialog", { name: "Use your own key" })).toBe(list);
  expect(refresh).toHaveBeenCalledWith({ queryKey: ["models"] });
});

it("reserves a Home chip with a key icon and keeps providers in its tooltip", () => {
  mount(<NextStepCards variant="chips" steps={[
    { id: "one", title: "First", icon: "mail", description: "Test", prompt: "Hello" },
    { id: "two", title: "Last", icon: "mail", description: "Test", prompt: "Hello" },
  ]} onStart={vi.fn()} />);
  const chip = screen.getByRole("button", { name: "Use your own model key" });
  expect(chip.querySelector(".lucide-key-round")).toBeTruthy();
  expect(chip.title).toContain("Example AI");
  expect(chip.title).toContain("Custom endpoint");
  expect(screen.getByText("First")).toBeVisible();
  expect(screen.queryByText("Last")).toBeNull();
});

it("opens personal hosted setup from the intro without starting a chat",async()=>{
  const start=vi.fn();
  const user=mount(<NextStepCards steps={[{id:"one",title:"First",icon:"mail",description:"Test",prompt:"Hello"}]} onStart={start}/>);
  await user.click(screen.getByRole("button",{name:/Use your own model key.*Example AI/}));
  await user.click(screen.getByRole("button",{name:"Connect your key"}));
  expect(fake.connect).toHaveBeenCalledWith({serviceSlug:"llm-example",personal:true},expect.anything());
  expect(start).not.toHaveBeenCalled();
});

it("leaves the original recommendations alone outside the cohort",()=>{
  fake.enabled=false;
  mount(<NextStepCards steps={[{id:"one",title:"First",icon:"mail",description:"Test",prompt:"Hello"}]} onStart={vi.fn()}/>);
  expect(screen.queryByText(/Use your own model key/)).toBeNull();
  expect(screen.getByText("First")).toBeTruthy();
});

it("picks a connected model for a thread or agent only on explicit action",async()=>{
  const pick=vi.fn();
  const provider:OwnProvider={slug:"llm-example",name:"Example AI",protocol:"openai_responses",
    connections:[{id:"conn",label:"Work",granted:true,declaration:null,models:[{id:"nyxid/own-example",name:"Example Model"}]}]};
  const user=mount(<OwnModels providers={[provider]} open onClose={vi.fn()} onPick={pick}/>);
  expect(pick).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button",{name:/Example Model.*Your key/}));
  expect(pick).toHaveBeenCalledWith("nyxid/own-example");
});

it("saves multiple custom model IDs without a credential and retries metadata without duplicating the service",async()=>{
  fake.create.mockResolvedValue({id:"custom-id"});
  fake.put.mockRejectedValueOnce(new Error("internal")).mockResolvedValueOnce(undefined);
  const user=mount(<OwnModels providers={[{slug:null,name:"",protocol:null,connections:[]}]} open onClose={vi.fn()}/>);
  await user.click(screen.getByText("Add endpoint"));
  await user.type(screen.getByLabelText("Base URL"),"https://models.example.com/v1");
  await user.click(screen.getByLabelText("No key required"));
  await user.type(screen.getByLabelText(/Model IDs/),"model-A, org/model-B");
  await user.click(screen.getByText("Save models"));
  await screen.findByRole("alert");
  await user.click(screen.getByText("Save models"));
  await waitFor(()=>expect(fake.put).toHaveBeenCalledTimes(2));
  expect(fake.create).toHaveBeenCalledTimes(1);
  expect(fake.create).toHaveBeenCalledWith(expect.objectContaining({auth_method:"none",credential:undefined}));
  expect(fake.put).toHaveBeenCalledWith("/assistant/nyxagent/own-models/custom-id",expect.objectContaining({models:["model-A","org/model-B"],images:false}));
});
