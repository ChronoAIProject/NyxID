import { withAccountPanelSearch, type AccountPanelSearch } from "./account-panel-search";
import { skillTemplateSlug } from "./skill-templates";
import { isSkillSetupId } from "./skill-template-handoff";

/**
 * The `/assistant` search contract, in one place: the router validates with
 * it and the page reads with it, so the two cannot drift into disagreeing
 * about what a draft is.
 *
 * - `c`     addresses a conversation, or a server-linked `nyxg-*` group (read as `g`).
 * - `draft` is the pre-provision "New chat" state. The button paints an
 *   empty thread under `?draft` immediately, then swaps in `?c=<id>` once
 *   the actor lands (see AssistantPage.createNewChat).
 * - `agent` selects a NyxBot agent: with `draft` it is the agent a new
 *   thread starts with; alone it lands on that agent's latest thread.
 * - `g`     opens a NyxBot group chat. With no `c`, `draft`, `agent` or `g`
 *   the NyxAgent engine shows the NyxBot home.
 * - `details` opens the agent details sheet on one tab (`grants` is Access; `skills`,
 *   `overview`, `memory` and `channels` keep their names) for `agent`, else the open thread's agent. The sheet is URL
 *   state, so a server link (`AssistantPage::AgentDetails`) survives reload
 *   and Back closes it; an inaccessible or destroyed agent shows an explicit
 *   no-access state instead of falling back to NyxBot.
 * - `mock` preserves the dev-only HTTP fixture boundary across router writes.
 * - `skill` opens a gallery launch, and `template` presents the overview while history loads.
 *
 * `draft` is accepted as a boolean and as the string "true": the router's
 * search parser hands back a real boolean for its own round-tripped links,
 * but a hand-typed or copy-pasted URL arrives as a string.
 */
export const AGENT_DETAILS_TABS = [
  "overview",
  "grants",
  "skills",
  "memory",
  "channels",
] as const;
export type AgentDetailsTab = (typeof AGENT_DETAILS_TABS)[number];

export interface AssistantSearch extends AccountPanelSearch {
  readonly c?: string;
  readonly run?: string;
  readonly card?: string;
  readonly proposal?: string;
  readonly draft?: boolean;
  readonly tour?: true;
  readonly from?: "learn" | "workspaces";
  readonly agent?: string;
  readonly details?: AgentDetailsTab;
  /** Focus one connection in the agent Channels tab. */
  readonly connection?: string;
  /** Reveal a machine capability editor in Access. */
  readonly machine?: string;
  readonly g?: string;
  readonly mock?: 1;
  readonly skill?: string;
  readonly skillSetup?: string;
  readonly template?: string;
}

function agentDetailsTab(value: unknown): AgentDetailsTab | undefined {
  return AGENT_DETAILS_TABS.find((tab) => tab === value);
}

function parseChatSearch(
  search: Record<string, unknown>,
): Omit<AssistantSearch, keyof AccountPanelSearch> {
  const workspaceDraft = search.from === "workspaces" && !search.c && !search.agent && !search.g;
  const linkedGroup = search.draft !== true && search.draft !== "true" &&
    typeof search.c === "string" && /^nyxg-[a-fA-F0-9]{32}$/.test(search.c) ? search.c : undefined;
  const group = typeof search.g === "string" && search.g ? search.g : linkedGroup;
  const hasOtherTarget = ["c", "draft", "agent", "g", "machine", "card", "proposal", "details", "connection", "panel"]
    .some((key) => search[key] !== undefined);
  const template = hasOtherTarget ? undefined : skillTemplateSlug(search.skill);
  const launchedTemplate = typeof search.c === "string" && /^nyxa-[0-9a-f]{32}$/.test(search.c)
    ? skillTemplateSlug(search.template) : undefined;
  return {
    ...(launchedTemplate ? { template: launchedTemplate } : {}),
    ...(template ? { skill: template } : {}),
    ...(template && search.from === "learn" ? { from: "learn" as const } : {}),
    ...(template && isSkillSetupId(search.skillSetup) ? { skillSetup: search.skillSetup } : {}),
    ...(typeof search.c === "string" && !linkedGroup ? { c: search.c } : {}),
    ...(typeof search.c === "string" && !group && typeof search.run === "string" && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(search.run)
      ? { run: search.run } : {}),
    ...(typeof search.card === "string" && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(search.card)
      ? { card: search.card }
      : {}),
    ...(typeof search.proposal === "string" && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(search.proposal)
      ? { proposal: search.proposal } : {}),
    ...(search.draft === true || search.draft === "true"
      ? { draft: true, ...(workspaceDraft ? { from: "workspaces" as const } : {}) }
      : {}),
    ...(search.tour === true || search.tour === "true" ? { tour: true as const } : {}),
    ...(typeof search.agent === "string" && search.agent
      ? { agent: search.agent }
      : {}),
    ...(agentDetailsTab(search.details) !== undefined
      ? { details: agentDetailsTab(search.details) }
      : {}),
    ...(search.details === "channels" && typeof search.connection === "string" && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(search.connection)
      ? { connection: search.connection } : {}),
    ...(search.details === "grants" && typeof search.machine === "string" && search.machine
      ? { machine: search.machine } : {}),
    ...(group ? { g: group } : {}),
    ...(search.mock === 1 || search.mock === "1"
      ? { mock: 1 as const }
      : {}),
  };
}

export const workspaceDraftKey = "screen:nyxagent:workspace-setup";

export const parseAssistantSearch = withAccountPanelSearch(parseChatSearch);
