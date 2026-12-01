import {cleanup,render,screen} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import {QueryClient,QueryClientProvider} from "@tanstack/react-query";
import {afterEach,expect,it,vi} from "vitest";
import {appI18n} from "@/i18n/instance";
import zhTW from "@/i18n/locales/app/assistant/zh-TW.json";
import zh from "@/i18n/locales/app/assistant/zh-CN.json";
import {FEATURE_FLAG} from "@/lib/feature-flags";
import {AssistantSearchDialog} from "./assistant-search";

let orgEnabled = true;
const open = vi.fn();
const prepare = vi.fn(() => open);
vi.mock("@/hooks/use-account-panel",() => ({useAccountPanel:() => ({prepareMenuOpen:prepare})}));
vi.mock("@/hooks/use-feature-flag",() => ({useFeature:(flag:string) => flag === FEATURE_FLAG.NYXAGENT_ENGINE || (flag === FEATURE_FLAG.ORG_AGENTS && orgEnabled)}));
vi.mock("@tanstack/react-router",() => ({useNavigate:() => vi.fn(),useRouterState:({select}:{select:(state:unknown)=>unknown}) => select({location:{search:{}}})}));
vi.mock("@/hooks/use-nyxbot-agents",async (original) => ({...await original<typeof import("@/hooks/use-nyxbot-agents")>(),useNyxBotAgents:() => ({data:{agents:[]}})}));
vi.mock("@/hooks/use-nyxbot-groups",() => ({useNyxBotGroups:() => ({data:[]})}));
afterEach(() => {cleanup();vi.clearAllMocks();orgEnabled=true;});
it("finds organization limits by specialist keywords and opens the organization section",async () => {
  const client = new QueryClient();
  const done = vi.fn();
  render(<QueryClientProvider client={client}><AssistantSearchDialog open onOpenChange={done}/></QueryClientProvider>);
  const user = userEvent.setup();
  await user.type(screen.getByRole("combobox"),"live specialists");
  await user.click(screen.getByRole("option",{name:/Organization agent limits/}));
  expect(prepare).toHaveBeenCalledWith("nyxbot",{panelTab:"tasks/organizations"},null,expect.any(Function));
  expect(open).toHaveBeenCalledOnce();
  expect(done).toHaveBeenCalledWith(false);
  client.clear();
});
it("hides organization limits while the flag is off",() => {
  orgEnabled=false;
  const client=new QueryClient();
  render(<QueryClientProvider client={client}><AssistantSearchDialog open onOpenChange={vi.fn()}/></QueryClientProvider>);
  expect(screen.queryByRole("option",{name:/Organization agent limits/})).not.toBeInTheDocument();
  client.clear();
});

it.each([["zh-CN","组织智能体上限"],["zh-TW","組織代理程式上限"]] as const)("translates the organization limits entry in %s",async (language,label) => {
  appI18n.addResourceBundle(language,"app",language === "zh-CN" ? zh : zhTW,true,true);
  await appI18n.changeLanguage(language);
  const client=new QueryClient();
  try {
    render(<QueryClientProvider client={client}><AssistantSearchDialog open onOpenChange={vi.fn()}/></QueryClientProvider>);
    await userEvent.setup().type(screen.getByRole("combobox"),"specialists");
    expect(screen.getByRole("option",{name:new RegExp(label)})).toBeVisible();
    expect(screen.queryByRole("option",{name:/Organization agent limits/})).not.toBeInTheDocument();
  } finally {
    cleanup();
    client.clear();
    await appI18n.changeLanguage("en");
  }
});
