import { ACCOUNT_SETTINGS_SECTIONS, ACCOUNT_SETTINGS_TITLES } from "@/lib/account-settings-sections";
import { BILLING_SECTIONS, BILLING_SECTION_TITLES } from "@/lib/billing-sections";
import { accountSettingsSearchTerms, billingSearchTerms } from "@/lib/settings-search";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useRef, useState, type ComponentType, type ReactNode } from "react";
import { useQuery } from "@tanstack/react-query";
import { useNavigate, useRouterState } from "@tanstack/react-router";
import { Command } from "cmdk";
import {
  Bell,
  BookOpen,
  Bot,
  Box,
  CalendarClock,
  ChartNoAxesCombined,
  House,
  SquarePen,
  KeyRound,
  LayoutGrid,
  MessageCircle,
  Monitor,
  Moon,
  Search,
  Settings,
  Settings2,
  ShieldCheck,
  SlidersHorizontal,
  Sun,
  SunMoon,
  Users,
  WalletCards,
} from "lucide-react";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { SEARCH_SHORTCUT_ARIA, SEARCH_SHORTCUT_KEYS } from "@/hooks/use-assistant-search-shortcut";
import { useAssistantDrawerDismiss } from "@/components/assistant/assistant-drawer-context";
import { NYXBOT_SETTINGS_SECTIONS, NYXBOT_SETTINGS_TITLES } from "@/lib/assistant/nyxbot-settings-sections";
import { nyxBotSettingsSearchTerms } from "@/lib/assistant/nyxbot-settings-search";
import { useAccountPanel } from "@/hooks/use-account-panel";
import { useNotificationsEnabled } from "@/hooks/use-assistant-notifications";
import { useFeature } from "@/hooks/use-feature-flag";
import { nyxBotQueryKeys, useNyxBotAgents } from "@/hooks/use-nyxbot-agents";
import { useNyxBotGroups } from "@/hooks/use-nyxbot-groups";
import { assistantJson } from "@/lib/assistant/assistant-http";
import type { AccountPanel, AccountPanelParams } from "@/lib/assistant/account-panel-search";
import { agentTitle } from "@/lib/assistant/nyxbot-labels";
import { requestNewChat } from "@/lib/assistant/composer-focus";
import { parseAssistantSearch } from "@/lib/assistant/search";
import { SearchGlyph } from "./sidebar-nav-glyphs";
import { HeaderTooltipGroup } from "./header-tooltips";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { nyxAgentIndexSchema } from "@/schemas/assistant-nyxagent";
import { useAuthStore } from "@/stores/auth-store";
import { useThemeStore, type ThemeMode } from "@/stores/theme-store";
import { isBillingAvailable } from "@/types/api";

/** Recent chats shown before the user types; typing searches every loaded chat. */
const RECENT_PREVIEW = 8;
const RECENT_LIMIT = 50;

export function AssistantSearchButton({ onOpen }: { readonly onOpen: () => void }) {
  useUiTranslation();
  return (
    <HeaderTooltipGroup>
    <Tooltip>
        <TooltipTrigger asChild>
          <button data-icon-button=""
            type="button"
            onClick={onOpen}
            aria-label={translateUi("Search")}
            aria-keyshortcuts={SEARCH_SHORTCUT_ARIA}
            aria-haspopup="dialog"
            className="flex shrink-0 items-center justify-center rounded-lg text-text-tertiary transition-[color,background-color,transform,translate,scale] duration-150 ease-out-strong hover:bg-overlay hover:text-foreground active:scale-[0.97] active:duration-100 focus-visible:outline-2 focus-visible:outline-ring"
          >
            <SearchGlyph className="h-4 w-4" />
          </button>
        </TooltipTrigger>
        <TooltipContent side="bottom" sideOffset={6} className="flex items-center gap-2 py-1 pr-1.5">{translateUi("Search")}<span aria-hidden="true" className="flex gap-0.5">
            {SEARCH_SHORTCUT_KEYS.map((key) => (
              <kbd key={key} className="flex h-5 min-w-5 items-center justify-center rounded-[4px] border border-hairline bg-overlay-strong px-1 font-sans text-12 text-text-tertiary">
                {key}
              </kbd>
            ))}
          </span>
        </TooltipContent>
    </Tooltip>
    </HeaderTooltipGroup>
  );
}

export function AssistantSearchDialog({
  open,
  onOpenChange,
}: {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}) {
  useUiTranslation();
  const newChat = useRef(false);
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        scrollMode="body"
        className="md:max-w-2xl md:p-0 md:pt-0"
        aria-describedby={undefined}
        onCloseAutoFocus={(event) => {
          if (!newChat.current) return;
          // New chat takes the caret in place of the search button.
          newChat.current = false;
          event.preventDefault();
          requestNewChat();
        }}
      >
        <DialogTitle className="sr-only">{translateUi("Search")}</DialogTitle>
        <DialogDescription className="sr-only">{translateUi("Search chats, pages, settings and commands.")}</DialogDescription>
        {open ? <SearchCommand onDone={() => onOpenChange(false)} onNewChat={() => { newChat.current = true; }} /> : null}
      </DialogContent>
    </Dialog>
  );
}

interface Entry {
  readonly id: string;
  readonly label: string;
  readonly icon: ComponentType<{ className?: string }>;
  readonly keywords?: readonly string[];
  readonly hint?: string;
  readonly run: () => void;
}

function SearchCommand({ onDone, onNewChat }: { readonly onDone: () => void; readonly onNewChat: () => void }) {
  useUiTranslation();
  const notificationsEnabled = useNotificationsEnabled();
  const systemSkillsEnabled = useFeature(FEATURE_FLAG.SYSTEM_SKILLS);
  const adaptersEnabled = useFeature(FEATURE_FLAG.NYXBOT_ADAPTERS);
  const cmaEnabled = useFeature(FEATURE_FLAG.ASSISTANT_CMA_SANDBOXES);
  const orgAgentsEnabled = useFeature(FEATURE_FLAG.ORG_AGENTS);
  const [query, setQuery] = useState("");
  const typing = query.trim().length > 0;
  const sandboxLabel = translateUi("Sandboxes");
  // Owners can still find recovery controls when setup stopped before a task opened.
  const searchingForSandboxes = ["sandbox", "sandboxes", sandboxLabel.toLowerCase()].includes(query.trim().toLowerCase());
  const navigate = useNavigate();
  const mock = useRouterState({
    select: (state) => parseAssistantSearch(state.location.search as Record<string, unknown>).mock,
  });
  const userId = useAuthStore((state) => state.user?.id);
  const billingAvailable = useAuthStore((state) => isBillingAvailable(state.user));
  const nyxagentEnabled = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const agents = useNyxBotAgents(nyxagentEnabled);
  const groups = useNyxBotGroups(nyxagentEnabled);
  const recent = useQuery({
    queryKey: [...nyxBotQueryKeys.threads(userId), "search-recent"],
    queryFn: async () =>
      nyxAgentIndexSchema.parse(
        await assistantJson(`/assistant/nyxagent/conversations?limit=${RECENT_LIMIT}`),
      ).conversations,
    enabled: nyxagentEnabled && Boolean(userId),
  });
  const { prepareMenuOpen } = useAccountPanel();
  const dismissDrawer = useAssistantDrawerDismiss();
  const setTheme = useThemeStore((state) => state.setMode);

  function go(to: string, search: Record<string, unknown> = {}) {
    onDone();
    void navigate({ to: to as never, search: { ...search, ...(mock ? { mock: 1 } : {}) } as never });
  }
  function panel(name: AccountPanel, params: AccountPanelParams = {}) {
    // Let the dialog close (and hand focus back) before the panel opens.
    const openPanel = prepareMenuOpen(name, params, null, dismissDrawer);
    onDone();
    openPanel();
  }
  function theme(mode: ThemeMode) {
    setTheme(mode);
    onDone();
  }

  const agentList = (agents.data?.agents ?? []).filter((agent) => agent.status !== "destroyed");
  const agentNames = new Map(agentList.map((agent) => [agent.id, agentTitle(agent)]));
  const restricted = new Set(agentList.filter((agent) => agent.can_use === false).map((agent) => agent.id));
  const chats: Entry[] = (recent.data ?? [])
    .filter((chat) => !chat.agent || !restricted.has(chat.agent.id))
    .slice(0, typing ? RECENT_LIMIT : RECENT_PREVIEW)
    .map((chat) => ({
      id: `chat:${chat.id}`,
      label: chat.title || translateUi("New conversation"),
      icon: MessageCircle,
      hint: chat.agent ? agentNames.get(chat.agent.id) : undefined,
      keywords: chat.agent ? [agentNames.get(chat.agent.id) ?? ""] : [],
      run: () => go("/assistant", { c: chat.id }),
    }));
  const people: Entry[] = typing
    ? [
        ...agentList.map((agent) => ({
          id: `agent:${agent.id}`,
          label: agentTitle(agent),
          icon: Bot,
          hint: agent.kind === "nyxbot" ? "NyxBot" : translateUi("Specialist"),
          keywords: [agent.name, "agent"],
          run: () => go("/assistant", agent.can_use === false ? { agent: agent.id, details: "overview" } : { agent: agent.id }),
        })),
        ...(groups.data ?? []).map((group) => ({
          id: `group:${group.id}`,
          label: group.name,
          icon: Users,
          hint: translateUi("Group"),
          keywords: ["group", "crew"],
          run: () => go("/assistant", { g: group.id }),
        })),
      ]
    : [];
  const pages: Entry[] = [
    nyxagentEnabled
      ? { id: "page:home", label: translateUi("New chat"), icon: SquarePen, keywords: ["home"], run: () => { onNewChat(); go("/assistant"); } }
      : { id: "page:home", label: translateUi("Home"), icon: House, run: () => go("/assistant") },
    { id: "page:learn", label: translateUi("Learn"), icon: BookOpen, keywords: ["templates"], run: () => go("/assistant/learn") },
    { id: "page:plugins", label: translateUi("Plugins"), icon: LayoutGrid, run: () => go("/assistant/plugins") },
    { id: "page:approvals", label: translateUi("Approvals"), icon: ShieldCheck, run: () => go("/assistant/approvals") },
    { id: "page:automations", label: translateUi("Automations"), icon: CalendarClock, keywords: ["schedule", "webhook", "trigger"], run: () => go("/assistant/automations") },
    { id: "page:machines", label: translateUi("Machines"), icon: Monitor, keywords: ["node", "computer"], run: () => go("/assistant/machines") },
    ...(cmaEnabled && searchingForSandboxes
      ? [{ id: "page:sandboxes", label: sandboxLabel, icon: Box, keywords: ["sandboxes"], run: () => go("/assistant/sandboxes") }]
      : []),
    { id: "page:logins", label: translateUi("Saved logins"), icon: KeyRound, keywords: ["password", "machine"], run: () => go("/assistant/machines", { tab: "logins" }) },
  ];
  const settings: Entry[] = [
    { id: "settings", label: translateUi("Account Settings"), icon: Settings, run: () => panel("settings") },
    ...ACCOUNT_SETTINGS_SECTIONS.map(section => ({
      id: `settings:${section}`, label: translateUi(ACCOUNT_SETTINGS_TITLES[section]), hint: translateUi("Account Settings"), icon: Settings,
      keywords: accountSettingsSearchTerms(section), run: () => panel("settings", { panelTab: section }),
    })),
    ...(nyxagentEnabled
      ? [{ id: "nyxbot", label: translateUi("NyxBot settings"), icon: Settings2, keywords: ["access mode", "channels", "bots"], run: () => panel("nyxbot") },
          ...NYXBOT_SETTINGS_SECTIONS
            .filter(section => (section !== "channels/adapters" || adaptersEnabled) && (section !== "notifications" || notificationsEnabled) && (section !== "tasks/organizations" || orgAgentsEnabled))
            .map(section => ({
              id: `nyxbot-${section}`,
              label: translateUi(section === "tasks/organizations" ? "Organization agent limits" : NYXBOT_SETTINGS_TITLES[section]),
              hint: translateUi("NyxBot settings"),
              icon: Settings2,
              keywords: ["NyxBot", section, "settings", ...nyxBotSettingsSearchTerms(section, systemSkillsEnabled)],
              run: () => panel("nyxbot", { panelTab: section }),
            }))]
      : []),
    ...(billingAvailable ? BILLING_SECTIONS.map(section => ({
      id: `billing:${section}`, label: translateUi(BILLING_SECTION_TITLES[section]), hint: translateUi("Billing & Usage"), icon: section.startsWith("usage") ? ChartNoAxesCombined : WalletCards,
      keywords: billingSearchTerms(section), run: () => panel("billing", { panelTab: section.startsWith("usage") ? "usage" : "billing", panelSection: section.includes("/") ? section : undefined }),
    })) : []),
    { id: "notifications", label: translateUi("Notification settings"), icon: Bell, keywords: ["approvals", "push", "telegram"], run: () => panel("settings", { panelTab: "notifications" }) },
    { id: "studio", label: translateUi("Open Studio"), icon: SlidersHorizontal, keywords: ["dashboard"], run: () => go("/dashboard") },
  ];
  const appearance: Entry[] = [
    { id: "theme:light", label: translateUi("Theme: Light"), icon: Sun, keywords: ["appearance", "mode"], run: () => theme("light") },
    { id: "theme:dark", label: translateUi("Theme: Dark"), icon: Moon, keywords: ["appearance", "mode"], run: () => theme("dark") },
    { id: "theme:system", label: translateUi("Theme: System"), icon: SunMoon, keywords: ["appearance", "mode", "auto"], run: () => theme("system") },
  ];

  return (
    <Command label={translateUi("Search")} loop filter={matches} className="flex min-h-0 flex-1 flex-col">
      <div className="flex items-center gap-3 border-b border-border/60 px-5 pr-12 md:px-6 md:pr-12">
        <Search aria-hidden="true" className="h-4 w-4 shrink-0 text-text-tertiary" />
        <Command.Input
          value={query}
          onValueChange={setQuery}
          placeholder={translateUi("Search chats, pages and settings...")}
          className="h-14 w-full bg-transparent text-14 text-foreground outline-none placeholder:text-text-tertiary"
        />
      </div>
      <Command.List className="assistant-scrollbar min-h-0 flex-1 overflow-y-auto overscroll-contain p-2 md:max-h-[min(60vh,520px)]">
        <Command.Empty className="px-3 py-8 text-center text-15 text-text-tertiary">{translateUi("No results.")}</Command.Empty>
        {nyxagentEnabled ? (
          <Section heading={translateUi("Recent chats")}>
            {recent.isPending ? (
              <Command.Loading>
                <p className="px-3 py-2 text-14 text-text-tertiary">{translateUi("Loading chats...")}</p>
              </Command.Loading>
            ) : null}
            {chats.map((entry) => <Row key={entry.id} entry={entry} />)}
          </Section>
        ) : null}
        {people.length ? (
          <Section heading={translateUi("Agents and groups")}>
            {people.map((entry) => <Row key={entry.id} entry={entry} />)}
          </Section>
        ) : null}
        <Section heading={translateUi("Go to")}>
          {pages.map((entry) => <Row key={entry.id} entry={entry} />)}
        </Section>
        {typing ? (
          <>
            <Section heading={translateUi("Settings")}>
              {settings.map((entry) => <Row key={entry.id} entry={entry} />)}
            </Section>
            <Section heading={translateUi("Appearance")}>
              {appearance.map((entry) => <Row key={entry.id} entry={entry} />)}
            </Section>
          </>
        ) : null}
      </Command.List>
    </Command>
  );
}

/**
 * Every typed word must appear in the entry's label, hint or keywords. Item
 * values are opaque ids, so they never match.
 */
function matches(_value: string, search: string, keywords?: string[]): number {
  const haystack = (keywords ?? []).join(" ").toLowerCase();
  const words = search.toLowerCase().split(/\s+/).filter(Boolean);
  return words.every((word) => haystack.includes(word)) ? 1 : 0;
}

function Section({ heading, children }: { readonly heading: string; readonly children: ReactNode }) {
  useUiTranslation();
  return (
    <Command.Group
      heading={heading}
      className="[&_[cmdk-group-heading]]:px-3 [&_[cmdk-group-heading]]:pb-1 [&_[cmdk-group-heading]]:pt-3 [&_[cmdk-group-heading]]:text-14 [&_[cmdk-group-heading]]:text-text-tertiary"
    >
      {children}
    </Command.Group>
  );
}

function Row({ entry }: { readonly entry: Entry }) {
  useUiTranslation();
  const Icon = entry.icon;
  return (
    <Command.Item
      value={entry.id}
      keywords={[entry.label, ...(entry.keywords ?? []), ...(entry.hint ? [entry.hint] : [])]}
      onSelect={entry.run}
      className="flex items-center gap-3 rounded-lg px-3 py-2 text-15 text-muted-foreground data-[selected=true]:bg-overlay-strong data-[selected=true]:text-foreground"
    >
      <Icon aria-hidden="true" className="h-4 w-4 shrink-0 text-text-tertiary" />
      <span className="min-w-0 flex-1 truncate">{entry.label}</span>
      {entry.hint ? <span className="shrink-0 text-13 text-text-tertiary">{entry.hint}</span> : null}
    </Command.Item>
  );
}
