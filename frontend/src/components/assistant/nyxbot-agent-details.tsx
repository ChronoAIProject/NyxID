import { useMachineAccess } from "@/hooks/use-machine-access";
import { Link } from "@tanstack/react-router";
import { OrgAgentMemberAccess } from "./org-agent-member-access";
import { OrgGuestGrantsAdoption } from "./org-guest-grants-adoption";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Label } from "@/components/ui/label";
import { useKeys } from "@/hooks/use-keys";
import { useNodes } from "@/hooks/use-nodes";
import { useSavedLogins } from "@/hooks/use-saved-logins";
import { describeChanges, changeList, labelValue, recordChanges } from "@/lib/grouped-form-changes";
import { DrawerSectionInfoContext } from "@/lib/drawer-section-info";
import { CompactTitleProvider, CompactChrome, CompactScroll } from "@/components/ui/compact-title";
import { useCompactTitle } from "@/lib/compact-title";
import { FormViewport } from "@/components/ui/form-viewport";
import { useVisualViewportBounds } from "@/lib/form-viewport";
import { DrawerSearchProvider, AgentDrawerSearch } from "./agent-drawer-search";
import { DrawerSearchTabContext, DrawerNavigationContext, useDrawerSearchTarget, type DrawerSearchTab } from "@/lib/drawer-search";
import {
  GroupedFormActions,
  GroupedFormScope,
  GroupedFormBar,
} from "@/components/ui/grouped-form";
import { GroupedDetailContext } from "@/lib/grouped-detail";
import { GroupedDraftBoundary, GroupedDraftDialog, GroupedDraftNavigation } from "@/components/ui/grouped-drafts";
import { useGroupedDraftGuard } from "@/lib/grouped-drafts";
import { CollaborationGuestControls } from "./collaboration-guest-controls";
import { GuestHandoff } from "./guest-handoff";
import { GuestReadiness } from "./guest-readiness";
import { GuildAgentDialog } from "./guild-agent-dialog";
import { ShareAgentDialog, SharedAgentMemory, SharedAgentProfile, SharedConsentCards } from "./shared-agent-controls";
import { AgentSkills } from "./agent-skills";
import { AgentConnections } from "./agent-connections";
import { AgentVoiceService } from "./agent-voice-service";
import { AgentLearningReview } from "./agent-learning-review";
import { MachineCapabilities } from "./machine-capabilities";
import { AgentOperationScopes } from "./agent-operation-scopes";
import { MachineGrantPicker } from "./machine-grant-picker";
import { AgentAutomations } from "./automation-preferences";
import { useContext, useEffect, useLayoutEffect, useRef, useState, type ComponentProps, type RefObject } from "react";
import { createPortal } from "react-dom";
import { zodResolver } from "@hookform/resolvers/zod";
import { useQueryClient } from "@tanstack/react-query";
import { Trash2, X } from "lucide-react";
import {
  GroupedList,
  GroupedRow,
  GroupedInput,
  GroupedTextarea,
  GroupedSelectTrigger,
  GroupedFooter,
  GroupedDisclosure,
} from "@/components/ui/grouped-list";
import {
  SegmentedControl,
  SegmentedControlList,
  SegmentedControlTrigger,
  SegmentedControlContent,
} from "@/components/ui/segmented-control";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  Form,
  FormControl,
  FormDescription,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
  useAppForm,
} from "@/components/ui/form";

import {
  Select,
  SelectContent,
  SelectItem,
  SelectValue,
} from "@/components/ui/select";
import {
  Sheet,
  SheetContent,
  SheetClose,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import { Switch } from "@/components/ui/switch";
import { ErrorBanner } from "@/components/shared/error-banner";
import { ChannelBotsManager } from "@/components/assistant/nyxbot-channels";
import {
  PERSONA_HINT,
  ServiceGrantPicker,
} from "@/components/assistant/nyxbot-agent-forms";
import { AgentAvatar } from "@/components/assistant/nyxbot-agent-avatar";
import { ASSISTANT_PANEL_SCRIM } from "./ui/surfaces";
import { AvatarRenderer } from "./avatar/avatar-renderer";
import { AvatarPreviewContext, type AvatarPreview } from "./avatar/avatar-preview-context";
import { useDocumentTheme } from "@/lib/assistant/use-avatar-environment";
import { useRosterActivity } from "@/hooks/use-agent-activity";
import { AgentAvatarEditor } from "@/components/assistant/agent-avatar-editor";
import {
  nyxBotQueryKeys,
  useDeleteNyxBotAgent,
  useDestroyNyxBotAgent,
  useForgetNyxBotMemory,
  useRememberNyxBotMemory,
  useNyxBotAgent,
  useNyxBotChannels,
  useGuestReadiness,
  useNyxBotSettings,
  useNyxAgentModels,
  useSetNyxBotAgentGrants,
  useUpdateNyxBotAgent,
} from "@/hooks/use-nyxbot-agents";
import { ApiError } from "@/lib/api-client";
import { nyxAgentTransport } from "@/lib/assistant/nyxagent-transport";
import type { AgentDetailsTab } from "@/lib/assistant/search";
import {
  modelDisplayName,
  ACCESS_MODE_DESCRIPTION,
  ACCESS_MODE_LABEL,
  AGENT_STATUS_LABEL,
  agentHandle,
  agentTitle,
  effectiveAccessMode,
} from "@/lib/assistant/nyxbot-labels";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { OwnModels } from "./own-models";
import { ModelSelect } from "@/components/assistant/nyxbot-access-controls";
import { reasoningOptions, effortLabel } from "./reasoning-options";
import { ReasoningSelect } from "./reasoning-select";
import { formatDateTime } from "@/lib/utils";
import {
  ASSISTANT_AGENT_DISPLAY_NAME_MAX,
  ASSISTANT_MEMORY_NOTE_MAX,
  assistantMemoryNoteSchema,
  ASSISTANT_AGENT_PERSONA_MAX,
  ASSISTANT_AGENT_VOICE_INSTRUCTIONS_MAX,
  assistantAgentGrantsSchema,
  assistantAgentProfileSchema,
  nyxAgentAccessModeSchema,
  type AssistantAgent,
  type AssistantAgentGrants,
  type AssistantAgentMemoryNote,
  type AssistantGuestAccess,
  type AssistantAgentProfile,
} from "@/schemas/assistant-nyxagent";
import { HandOver } from "@/components/shared/handover-dialog";
import { OwnershipTransferDialog } from "@/components/shared/ownership-transfer-dialog";
import { useOutgoingTransfers, useOwnershipTransferAuthorization } from "@/hooks/use-ownership-transfers";
import { MoreSentTransfers, SentTransfer } from "@/components/shared/ownership-transfer-actions";
import { useAuthStore } from "@/stores/auth-store";

function errorMessage(error: unknown, fallback: string): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

/**
 * Who can widen a specialist's access, and why the agent itself cannot. Org
 * agents are maintained by the organization: only its maintainers approve.
 */
/**
 * When the header shrinks on scroll (or grows back), the agent's picture and
 * name glide to their new size instead of jumping: each starts from where it
 * was, scaled to its old size, and settles in 240 ms (transform only).
 * Positions are read relative to the header row, so the header's own slide
 * (CompactChrome) never skews them.
 */
function useGlideWithHeader(compact: boolean, avatar: RefObject<HTMLElement | null>, name: RefObject<HTMLElement | null>) {
  const last = useRef<{ compact: boolean; boxes: ({ x: number; y: number; size: number } | null)[] } | null>(null);
  useLayoutEffect(() => {
    const elements = [avatar.current, name.current];
    const boxes = elements.map((el, i) => el ? {
      x: el.offsetLeft,
      y: el.offsetTop + el.offsetHeight / 2,
      // The picture scales by its box, the name by its type size.
      size: i === 0 ? el.offsetHeight : parseFloat(getComputedStyle(el).fontSize),
    } : null);
    const previous = last.current;
    last.current = { compact, boxes };
    if (!previous || previous.compact === compact || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    elements.forEach((el, i) => {
      const from = previous.boxes[i], to = boxes[i];
      if (!el || !from || !to || !to.size) return;
      // Mid-glide, start from where it visibly is: the old box moved by the
      // running animation's current transform.
      const running = el.getAnimations().length > 0;
      const now = running ? new DOMMatrixReadOnly(getComputedStyle(el).transform === "none" ? undefined : getComputedStyle(el).transform) : null;
      el.getAnimations().forEach((animation) => animation.cancel());
      const x = from.x + (now?.e ?? 0), y = from.y + (now?.f ?? 0), size = from.size * (now?.a ?? 1);
      const scale = size / to.size;
      if (Math.abs(scale - 1) < 0.01 && Math.abs(x - to.x) < 0.5 && Math.abs(y - to.y) < 0.5) return;
      el.animate(
        [{ transform: `translate(${x - to.x}px, ${y - to.y}px) scale(${scale})` }, { transform: "none" }],
        { duration: 240, easing: "cubic-bezier(0.23, 1, 0.32, 1)" },
      );
    });
  });
}

export function accessAuthorityCopy(
  agent: AssistantAgent,
  requestMode: "denied" | "routed_to_nyxbot" | undefined,
): string {
  const sandbox = translateUi("This specialist is sandboxed: it cannot grant access to itself or to other agents.");
  const direct =
    translateUi("When you talk to it directly, it tells you what it is missing and continues; you grant access here.");
  if (agent.owner_kind === "org") {
    const org = agent.owner_name ?? "the organization";
    return agent.can_maintain === false
      ? translateUi("{{sandbox}} Only a maintainer of {{org}} (an Admin or Member) can approve or grant its access; you can view it but not change it.", { sandbox, org })
      : translateUi("{{sandbox}} Maintainers of {{org}}, including you, approve and grant its access here; your personal NyxBot cannot approve it on the organization's behalf.", { sandbox, org });
  }
  return requestMode === "routed_to_nyxbot"
    ? translateUi("{{sandbox}} {{direct}} Only for work NyxBot assigned, or in a group with NyxBot, do its requests go to NyxBot, which approves or denies them.", { sandbox, direct })
    : translateUi("{{sandbox}} {{direct}} Its requests are never routed: only work NyxBot assigned, or work in a group NyxBot is in, reports the missing access to NyxBot instead.", { sandbox, direct });
}

const GRANTS_SECTION_ID = "agent-details-grants";
const SKILLS_SECTION_ID = "agent-details-skills";

function orgPermissionDescription(agent: AssistantAgent) {
  if (agent.can_use && !agent.can_maintain) return translateUi("You can chat with this specialist. Its settings are read-only.");
  if (!agent.can_use && agent.can_maintain) return translateUi("You can maintain this specialist. Chat access is restricted.");
  if (!agent.can_use) return translateUi("You can view this specialist's profile.");
  return translateUi("Chats are private to you. Memory is shared with the organization.");
}

function isNoAccess(error: unknown): boolean {
  return error instanceof ApiError && (error.status === 403 || error.status === 404);
}

/** Says why the forms are read-only instead of leaving a silently dead Save button. */
function ReadOnlyNote({ agent }: { readonly agent: AssistantAgent }) {
  useUiTranslation();
  if (agent.status === "destroyed") {
    return (
      <section
        role="note"
        aria-label={translateUi("Agent destroyed")}
        className="space-y-1 px-4 py-2 text-13 text-text-tertiary"
      >
        <p className="font-medium text-foreground">
          {agentTitle(agent)}{translateUi(" was destroyed")}{agent.destroyed_at
            ? translateUi(" on {{value1}}", { value1: formatDateTime(agent.destroyed_at) })
            : ""}
          .
        </p>
        <p>{translateUi("Its grants, skills and settings are read-only and it no longer runs.")}{agent.kind === "specialist" && agent.can_maintain !== false
            ? translateUi(" You can delete it permanently below.")
            : ""}
        </p>
      </section>
    );
  }
  if (agent.share_role) return null;
  if (agent.can_maintain === false) {
    const org = agent.owner_name ?? "the organization";
    return (
      <section
        role="note"
        aria-label={translateUi("Read-only")}
        className="space-y-1 px-4 py-2 text-13 text-text-tertiary"
      >
        <p className="font-medium text-foreground">{translateUi("Read-only.")}</p>
        <p>{translateUi("Only a maintainer of ")}{org}{translateUi(" (an Admin or Member) can change its grants, skills and settings. You can view them.")}</p>
      </section>
    );
  }
  return null;
}

/**
 * Everything about one agent: its role, grants, memory, channel bots and
 * lifecycle. Opened from the thread header.
 */
export function AgentDetailsSheet(props: ComponentProps<typeof AgentDetailsSheetContent>) {
  useUiTranslation();
  return <GroupedDraftBoundary><CompactTitleProvider><AgentDetailsSheetContent {...props} /></CompactTitleProvider></GroupedDraftBoundary>;
}

function AgentDetailsSheetContent({
  agentId,
  agents,
  proposalId,
  connectionId,
  machineId,
  tab,
  open,
  onOpenChange,
  onDeleted,
}: {
  readonly agentId: string | undefined;
  readonly agents: readonly AssistantAgent[];
  readonly proposalId?: string;
  readonly connectionId?: string;
  readonly machineId?: string;
  readonly tab?: AgentDetailsTab;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly onDeleted: () => void;
}) {
  useUiTranslation();
  const viewportBounds = useVisualViewportBounds();
  const [detailContainer, setDetailContainer] = useState<HTMLDivElement | null>(
    null,
  );
  const [query, setQuery] = useState("");
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchHost, setSearchHost] = useState<HTMLDivElement | null>(null);
  const [avatarPreview, setAvatarPreview] = useState<AvatarPreview | null>(null);
  const avatarTheme = useDocumentTheme();
  const compact = useCompactTitle();
  const headerAvatar = useRef<HTMLSpanElement>(null);
  const headerName = useRef<HTMLParagraphElement>(null);
  useGlideWithHeader(compact, headerAvatar, headerName);
  const session = `${agentId}:${open}`;
  const [previousSession, setPreviousSession] = useState(session);
  if (previousSession !== session) {
    setPreviousSession(session);
    setQuery("");
    setSearchOpen(false);
  }
  const detail = useNyxBotAgent(agentId, open);
  const activityMood = useRosterActivity(detail.dataUpdatedAt, open);
  const returnFocus = useRef<HTMLElement | null>(null);
  const savedAgent = isNoAccess(detail.error) ? undefined : detail.data?.agent;
  const listed = agents.find((item) => item.id === agentId);
  const agent = savedAgent?.owner_kind === "org" && listed ? {
    ...savedAgent,
    can_use: listed.can_use === false ? false : savedAgent.can_use,
    can_maintain: listed.can_maintain === false ? false : savedAgent.can_maintain,
    can_govern: listed.can_govern === false ? false : savedAgent.can_govern,
  } : savedAgent;
  const requestMode = useNyxBotSettings(open).data?.specialist_access_requests;
  const noAccess = detail.error ? isNoAccess(detail.error) : false;
  const guard = useGroupedDraftGuard();
  async function close() {
    if (await guard!.confirmDiscard()) onOpenChange(false);
  }
  return (
    <Sheet open={open} onOpenChange={(next) => { if (next) onOpenChange(true); else void close(); }}>
      <GroupedDraftNavigation active={open} />
      <SheetContent
        ref={setDetailContainer}
        side="panel"
        overlayClassName={ASSISTANT_PANEL_SCRIM}
        showCloseButton={false}
        style={viewportBounds}
        onEscapeKeyDown={(event) => {
          if (query.trim()) {
            event.preventDefault();
            setQuery("");
            detailContainer?.querySelector<HTMLElement>('[role="searchbox"]')?.focus();
          } else if (searchOpen) {
            event.preventDefault();
            setSearchOpen(false);
            searchHost?.querySelector<HTMLButtonElement>('button[data-search-toggle]')?.focus();
          }
        }}
        className="agent-details-sheet flex w-[min(480px,calc(100vw-24px))] flex-col gap-0 overflow-clip p-0"
        onOpenAutoFocus={() => {
          returnFocus.current =
            document.activeElement instanceof HTMLElement
              ? document.activeElement
              : null;
        }}
        onCloseAutoFocus={(event) => {
          if (returnFocus.current?.isConnected) {
            event.preventDefault();
            returnFocus.current.focus({ preventScroll: true });
          }
        }}
      >
        <CompactChrome data-agent-header="" data-search-open={searchOpen} className="relative z-30 bg-panel px-4 pb-3 pt-3">
          <SheetHeader className="space-y-0 text-left">
            <SheetTitle className="sr-only">{translateUi("Agent details")}</SheetTitle>
            <div className={`agent-header-row relative flex min-h-8 items-center ${compact ? "gap-3" : "gap-4"}`}>
              {agent ? <>
                <span ref={headerAvatar} className={`agent-header-avatar flex shrink-0 items-center justify-center ${compact ? "size-8" : "size-14"}`}>
                  {avatarPreview?.agentId === agent.id ? <AvatarRenderer config={avatarPreview.config} kind={agent.kind} theme={avatarTheme} mood={avatarPreview.mood} eventKey={avatarPreview.eventKey} pixels={compact ? 32 : 56} animated={!compact} label={translateUi("Avatar preview")} className="block size-full"/> : <AgentAvatar agent={agent} size={compact ? "lg" : "2xl"} animated={!compact} mood={activityMood(agent)} />}
                </span>
                <p ref={headerName} title={agentTitle(agent)} className={`agent-header-name min-w-0 truncate ${compact ? "type-card-title" : "type-assistant-chat-title"} ${searchOpen ? "max-w-[30%] shrink" : "flex-1"}`}>{agentTitle(agent)}</p>
              </> : <span className="min-w-0 flex-1 type-card-title">{translateUi("Agent details")}</span>}
              <div ref={setSearchHost} className={searchOpen ? "min-w-0 flex-1" : "shrink-0"} />
              <SheetClose asChild>
                <button type="button" aria-label={translateUi("Close agent details")} data-icon-button="" className="agent-header-icon"><X aria-hidden className="size-4" /></button>
              </SheetClose>
            </div>
            <div className="agent-header-subtitle pt-2">
              {agent ? <>
                <SheetDescription className="text-13 text-text-tertiary">
                  {avatarPreview?.agentId === agent.id ? translateUi("Avatar preview") : [agentHandle(agent), translateUi(agent.kind === "nyxbot" ? "Personal agent" : "Specialist"), AGENT_STATUS_LABEL[agent.status], agent.owner_kind === "org" && agent.can_maintain === false ? undefined : translateUi(agent.memory_count === 1 ? "{{count}} memory" : "{{count}} memories", { count: agent.memory_count })].filter(Boolean).join(" · ")}
                  {agent.kind === "specialist" ? <span className="agent-header-created block">{translateUi("Created by {{creator}}", { creator: agent.created_by === "nyxbot" ? translateUi("NyxBot") : translateUi("you") })}</span> : null}
                </SheetDescription>
              </> : <SheetDescription>{noAccess ? translateUi("This agent is not available to you.") : translateUi("Loading agent...")}</SheetDescription>}
            </div>
          </SheetHeader>
        </CompactChrome>
        {detail.error ? (
          <div className="px-5 py-4">
            {noAccess ? (
              <section
                role="note"
                aria-label={translateUi("No access")}
                className="space-y-1 text-14 text-muted-foreground"
              >
                <p className="font-medium text-foreground">{translateUi("You cannot view this agent.")}</p>
                <p>{translateUi("It belongs to an organization you are not a member of, or it no longer exists. Its grants and skills cannot be shown or changed here.")}</p>
              </section>
            ) : (
              <ErrorBanner
                message={translateUi("Could not load this agent. {{value1}}", { value1: detail.error.message })}
                onRetry={() => void detail.refetch()}
              />
            )}
          </div>
        ) : null}
        {agent ? (
          <AvatarPreviewContext value={setAvatarPreview}><AgentDetailsContent
            key={`${agent.id}:${agent.can_maintain}:${agent.can_govern}`}
            searchHost={searchHost}
            searchOpen={searchOpen}
            setSearchOpen={setSearchOpen}
            query={query}
            setQuery={setQuery}
            agent={agent}
            agents={agents}
            proposalId={proposalId}
            connectionId={connectionId}
            machineId={machineId}
            tab={tab}
            requestMode={requestMode}
            memory={detail.data?.memory ?? []}
            onDeleted={onDeleted}
            onClose={() => void close()}
            detailContainer={detailContainer}
          /></AvatarPreviewContext>
        ) : null}
        <GroupedDraftDialog />
      </SheetContent>
    </Sheet>
  );
}

const DRAWER_TABS = [
  ["overview", "Overview"],
  ["grants", "Access"],
  ["skills", "Skills"],
  ["memory", "Memory"],
  ["channels", "Channels"],
] as const;

function AgentDetailsContent({
  searchHost,
  searchOpen,
  setSearchOpen,
  query,
  setQuery,
  agent,
  agents,
  proposalId,
  connectionId,
  machineId,
  tab,
  requestMode,
  memory,
  onDeleted,
  onClose,
  detailContainer,
}: {
  readonly agent: AssistantAgent;
  readonly agents: readonly AssistantAgent[];
  readonly proposalId?: string;
  readonly connectionId?: string;
  readonly machineId?: string;
  readonly tab?: AgentDetailsTab;
  readonly requestMode?: "denied" | "routed_to_nyxbot";
  readonly searchHost: HTMLElement | null;
  readonly searchOpen: boolean;
  readonly setSearchOpen: (open: boolean) => void;
  readonly query: string;
  readonly setQuery: (query: string) => void;
  readonly memory: readonly AssistantAgentMemoryNote[];
  readonly onDeleted: () => void;
  readonly onClose: () => void;
  readonly detailContainer: HTMLDivElement | null;
}) {
  useUiTranslation();
  const searching = Boolean(query.trim());
  const orgChannels = useFeature(FEATURE_FLAG.ORG_SPECIALIST_CHANNELS);
  const linkedChannels = useNyxBotChannels(agent.owner_kind === "org");
  const hasOrgChannel = linkedChannels.data?.some(
    (row) => row.agent_id === agent.id && row.org_specialist,
  );
  const canManageGuests =
    agent.owner_kind !== "org" || (orgChannels && agent.org_role === "admin");
  const [active, setActive] = useState<DrawerSearchTab>(
    tab ?? (proposalId ? "skills" : "overview"),
  );
  const panels = useRef<HTMLDivElement>(null);
  const [pageContainer, setPageContainer] = useState<HTMLDivElement | null>(null);
  const [editingAvatar, setEditingAvatar] = useState(false);
  const [progressHost, setProgressHost] = useState<HTMLDivElement | null>(null);
  const readOnly = agent.status === "destroyed" || agent.can_maintain === false;
  const tabs = DRAWER_TABS.filter(([value]) =>
    value === "channels"
      ? !agent.share_role &&
        (agent.owner_kind !== "org" || orgChannels || hasOrgChannel) &&
        agent.status !== "destroyed"
      : value === "memory"
        ? Boolean(agent.share_role) || agent.can_maintain !== false
        : true,
  );
  const selected = tabs.some(([value]) => value === active)
    ? active
    : "overview";
  const incoming = tab ?? (proposalId ? "skills" : "overview");
  const [previousIncoming, setPreviousIncoming] = useState(incoming);
  if (previousIncoming !== incoming) {
    setPreviousIncoming(incoming);
    setActive(incoming);
  }
  useEffect(() => {
    setQuery("");
    if (connectionId && incoming === "channels") return;
    const focusPanel = () => panels.current
      ?.querySelector<HTMLElement>("[data-panel]:not([hidden]) h2")
      ?.focus({ preventScroll: true });
    focusPanel();
    const frame = requestAnimationFrame(focusPanel);
    return () => cancelAnimationFrame(frame);
  }, [incoming, setQuery, connectionId]);
  useEffect(() => {
    if (connectionId && selected === "channels") return;
    panels.current
      ?.querySelector<HTMLElement>("[data-panel]:not([hidden]) [data-panel-scroll]")
      ?.scrollTo?.({ top: 0 });
  }, [selected, connectionId]);
  return (
    <DrawerSectionInfoContext value={true}><DrawerSearchProvider query={query}>
    <GroupedFormScope viewport>
    <FormViewport className="flex min-h-0 flex-1 flex-col">
    <SegmentedControl
      value={selected}
      onValueChange={(value) => setActive(value as DrawerSearchTab)}
      className="flex min-h-0 flex-1 flex-col gap-0"
    >
      <AgentDrawerSearch host={searchHost} open={searchOpen} setOpen={setSearchOpen} title={agentTitle(agent)} query={query} setQuery={setQuery} selected={selected} selectTab={setActive} container={detailContainer} />
      <div ref={setPageContainer} className={`relative order-1 flex min-h-0 flex-col gap-2 ${searching ? "shrink-0" : "flex-1"}`}>
      <CompactChrome className="bg-panel px-4 transition-shadow duration-200 data-[compact=true]:shadow-[0_1px_0_var(--color-line)]">
        <SegmentedControlList aria-label={translateUi("Agent details sections")} className="gap-0.5 p-0.5">
          {tabs.map(([value, label]) => (
            <SegmentedControlTrigger key={value} value={value} className="min-h-6 px-1.5 py-1 text-14 [[data-compact=true]_&]:py-0.5">
              {translateUi(label === "Memory" ? "Agent memory" : label)}
            </SegmentedControlTrigger>
          ))}
        </SegmentedControlList>
      </CompactChrome>
      <div
        ref={panels}
        hidden={searching}
        style={searching ? { display: "none" } : undefined}
        className="min-h-0 flex-1 overflow-hidden px-4"
      >
        {tabs.map(([value, label]) => (
          <SegmentedControlContent
            key={value}
            forceMount
            value={value}
            hidden={selected !== value}
            data-panel={value}
            className="h-full min-h-0 flex-col space-y-0 data-[state=active]:flex data-[state=inactive]:hidden"
          >
            <h2 tabIndex={-1} className="sr-only outline-none">
              {translateUi(label === "Memory" ? "Agent memory" : label)}
            </h2>
            <DrawerSearchTabContext.Provider value={value}>
            <GroupedDetailContext.Provider
              value={{
                container: pageContainer,
                visible: selected === value && !searching,
              }}
            >
              <GroupedFormScope collect>
                <CompactScroll data-panel-scroll="" active={selected === value && !searching} className="assistant-scrollbar flex-1 space-y-6 pb-6">
                  <ReadOnlyNote agent={agent} />
                  {value === "overview" ? (
                    <>
                      <GroupedList
                        title={translateUi("Ownership")}
                        search={{ id: "ownership", title: translateUi("Ownership"), keywords: [agent.owner_kind === "org" ? agent.owner_name ?? agent.owner_id : agent.share_role ? `Shared by ${agent.owner_name ?? agent.owner_id}` : "Personal agent", agent.org_role, agent.share_role].filter(Boolean).join(" ") }}
                        footer={
                          agent.owner_kind === "org"
                            ? agent.can_use !== undefined && agent.can_maintain !== undefined
                              ? orgPermissionDescription(agent)
                              : translateUi("Maintained by Admins and Members. Your role: {{value1}}.{{value2}}", { value1: translateUi(agent.org_role ?? "member"), value2: agent.can_maintain === false ? translateUi(" Read-only; viewers cannot maintain or chat.") : translateUi(" Chats are private to you; memory is shared with the organization.") })
                            : agent.share_role
                              ? translateUi("Your role: {{value1}}. Your chats and notes stay private.", { value1: agent.share_role })
                              : undefined
                        }
                      >
                        <GroupedRow
                          title={
                            agent.owner_kind === "org"
                              ? (agent.owner_name ?? agent.owner_id)
                              : agent.share_role
                                ? translateUi("Shared by {{value1}}", { value1: agent.owner_name ?? agent.owner_id })
                                : translateUi("Personal agent")
                          }
                        />
                        {!agent.share_role ? <ApprovalSummary agent={agent} /> : null}
                        {!readOnly && agent.kind === "specialist" && !agent.share_role && agent.owner_kind !== "org" && (
                          <SpecialistTransferAction key={agent.id} id={agent.id} name={agentTitle(agent)} />
                        )}
                      </GroupedList>
                      {agent.share_role ? (
                        <SharedAgentProfile agent={agent} />
                      ) : (
                        <ProfileForm agent={agent} />
                      )}
                      {!agent.share_role && !tabs.some(([tab]) => tab === "channels") ? <div ref={setProgressHost} /> : null}
                      <AgentAvatarEditor agent={agent} onEditingChange={setEditingAvatar} />
                      {agent.kind === "specialist" && agent.owner_kind === "org" && agent.owner_id && agent.can_govern === true && (
                        <OrgAgentMemberAccess orgId={agent.owner_id} agentId={agent.id} />
                      )}
                      <ShareAgentDialog agent={agent} />
                      {!agent.share_role && (agent.owner_kind === "org" ? agent.kind === "specialist" && agent.can_govern : !readOnly) &&
                        <GuildAgentDialog key={agent.id} agent={agent} />}
                      {!agent.share_role && agent.can_use !== false ? (
                        <AgentAutomations agentId={agent.id} />
                      ) : null}
                      {!agent.share_role &&
                      agent.kind === "specialist" &&
                      agent.can_maintain !== false ? (
                        <Lifecycle agent={agent} onDeleted={onDeleted} />
                      ) : null}
                    </>
                  ) : value === "grants" ? (
                    <>
                      {agent.share_role ? (
                        <SharedConsentCards agentId={agent.id} />
                      ) : (
                        <>
                          <ApprovalBehaviorForm agent={agent} />
                          {agent.kind === "specialist" ? (
                            <>
                              {(agent.owner_kind !== "org" || agent.org_role === "admin") && Boolean(agent.guest_approval_refusals?.length) && (
                                <GroupedList title={translateUi("Guest calls refused for approval")} footer={translateUi("To allow an operation, add an auto-allow rule for it on the connection or change the connection owner’s approval setting.")}>
                                  {agent.guest_approval_refusals?.map((refusal) => (
                                    <GroupedRow key={refusal.service_id} title={refusal.service_name}
                                      description={`${refusal.method} ${refusal.path_template ?? translateUi("Unlisted route")} · ${guestApprovalReason(refusal.reason)}`}
                                      accessory={<time dateTime={refusal.last_refused_at}>{formatDateTime(refusal.last_refused_at)}</time>}
                                    />
                                  ))}
                                </GroupedList>
                              )}
                              {agent.owner_kind === "org" && agent.can_maintain === false ? (
                                <ReadOnlyGrants agent={agent} requestMode={requestMode} />
                              ) : <GrantsForm
                                agent={agent}
                                requestMode={requestMode}
                              />}
                              {agent.can_maintain !== false ? (
                                <>
                                  <AgentOperationScopes
                                    agentId={agent.id}
                                    disabled={readOnly}
                                    drillIn
                                    visible={selected === "grants" && !searching}
                                    onClose={onClose}
                                    detailContainer={pageContainer}
                                  />
                                  {agent.owner_kind !== "org" ? (
                                    <CollaborationGuestControls
                                      agentId={agent.id}
                                      disabled={readOnly}
                                    />
                                  ) : null}
                                  {agent.owner_kind !== "org" && !agent.share_role && selected === "grants" && (
                                    <GuestHandoff agentId={agent.id} disabled={readOnly} />
                                  )}
                                  {canManageGuests ? (
                                    <AgentOperationScopes
                                      agentId={agent.id}
                                      disabled={readOnly}
                                      guests
                                      drillIn
                                      visible={selected === "grants" && !searching}
                                      onClose={onClose}
                                      detailContainer={pageContainer}
                                    />
                                  ) : null}
                                </>
                              ) : null}
                            </>
                          ) : (
                            <GroupedList
                              title={translateUi("Access")}
                              footer={translateUi("NyxBot can use your connected services and account, and is the only agent that can grant access to specialists. Machine capabilities are assigned separately. Approval behavior controls when it asks before acting.")}
                            >
                              <GroupedRow
                                search={{ id: "nyxbot-full-access", title: translateUi("Connected services and account"), breadcrumb: "Access", keywords: "Full access" }}
                                title={translateUi("Connected services and account")}
                                accessory={translateUi("Full access")}
                              />
                            </GroupedList>
                          )}
                          {agent.kind === "nyxbot" ||
                          agent.can_maintain !== false ? (
                            <MachineCapabilities
                              agentId={agent.id}
                              agent={agent}
                              initialMachineId={machineId}
                              disabled={readOnly}
                            />
                          ) : null}
                          <AgentConnections agent={agent} />
                          <AgentVoiceService agent={agent} />
                        </>
                      )}
                    </>
                  ) : value === "skills" ? (
                    <>
                      <AgentSkills
                        id={SKILLS_SECTION_ID}
                        agentId={agent.id}
                        readOnly={readOnly || Boolean(agent.share_role)}
                        kind={agent.kind}
                      />
                      {!agent.share_role && !(agent.owner_kind === "org" && agent.can_maintain === false) ? (
                        <AgentLearningReview
                          key={proposalId ?? ""}
                          agentId={agent.id}
                          proposalId={proposalId}
                          readOnly={readOnly}
                        />
                      ) : null}
                    </>
                  ) : value === "memory" ? (
                    agent.share_role ? (
                      <SharedAgentMemory agent={agent} />
                    ) : (
                      <MemoryList agent={agent} memory={memory} />
                    )
                  ) : (
                    <>
                      <ChannelBotsManager agents={agents} agent={agent} connectionId={selected === "channels" ? connectionId : undefined} />
                      <div ref={setProgressHost} />
                    </>
                  )}
                </CompactScroll>
                <GroupedFormBar />
              </GroupedFormScope>
            </GroupedDetailContext.Provider>
            </DrawerSearchTabContext.Provider>
          </SegmentedControlContent>
        ))}
      </div>
      </div>
    </SegmentedControl>
    </FormViewport>
    {!agent.share_role ? <DrawerSearchTabContext value={tabs.some(([tab]) => tab === "channels") ? "channels" : "overview"}>
      <ChannelProgressForm agent={agent} container={progressHost} breadcrumb={tabs.some(([tab]) => tab === "channels") ? "Channels" : "Overview"} />
    </DrawerSearchTabContext> : null}
    {!editingAvatar && <GroupedFormBar viewport />}
    </GroupedFormScope>
    </DrawerSearchProvider></DrawerSectionInfoContext>
  );
}

/** The access-mode select's value for "follow the workspace mode". */
const INHERIT = "inherit";

function SpecialistTransferAction({ id, name }: { readonly id: string; readonly name: string }) {
  const actor = useAuthStore((state) => state.user?.id);
  const authorization = useOwnershipTransferAuthorization("specialist", id, actor);
  const [open, setOpen] = useState(false);
  const outgoing = useOutgoingTransfers("specialist", id);
  const offers = outgoing.data?.filter((offer) =>
    offer.resource_kind === "specialist" && offer.resource_id === id,
  );
  if (!actor || (!authorization.data?.can_transfer && !offers?.length)) return null;
  return (
    <>
      {offers?.map((transfer) => (
        <GroupedRow key={transfer.invitation_id}>
          <SentTransfer transfer={transfer} />
        </GroupedRow>
      ))}
      <MoreSentTransfers query={outgoing} />
      {authorization.data?.can_transfer && <GroupedRow asChild>
        <button type="button" onClick={() => setOpen(true)}>{translateUi("Transfer")}</button>
      </GroupedRow>}
      {authorization.data?.can_transfer && <HandOver specialist={id} />}
      {open && authorization.data?.can_transfer && <OwnershipTransferDialog kind="specialist"
        resource={{ id, name, owner_user_id: actor, slug: null, platform: null }}
        onClose={() => setOpen(false)} />}
    </>
  );
}

function ProfileForm({ agent }: { readonly agent: AssistantAgent }) {
  useUiTranslation();
  const modelPolicy = useFeature(FEATURE_FLAG.ASSISTANT_MODEL_POLICY);
  const modelControls = useFeature(FEATURE_FLAG.ASSISTANT_MODEL_CONTROLS);
  const ownKeys = useFeature(FEATURE_FLAG.OWN_MODEL_KEYS);
  const [ownOpen, setOwnOpen] = useState(false);
  const advancedControls = modelPolicy || modelControls || ownKeys;
  const update = useUpdateNyxBotAgent();
  const models = useNyxAgentModels(advancedControls, { agentId: agent.id });
  const navigate = useContext(DrawerNavigationContext);
  const deviceVoice = useFeature(FEATURE_FLAG.VOICE_AGENT_KEY) && agent.owner_kind !== "org" && agent.status !== "destroyed";
  const nyxbot = agent.kind === "nyxbot";
  const readOnly = agent.status === "destroyed" || agent.can_maintain === false;
  const profileSchema = assistantAgentProfileSchema(agent.kind).omit({
    access_mode_override: true,
    channel_checking_notice: true,
  });
  const form = useAppForm<Omit<AssistantAgentProfile, "access_mode_override" | "channel_checking_notice">>({
    resolver: zodResolver(profileSchema),
    resetOptions: { keepDirtyValues: true },
    values: {
      name: agent.name,
      display_name: agent.display_name ?? "",
      description: agent.description,
      persona: agent.persona ?? "",
      voice_instructions: agent.voice_instructions ?? "",
      model: agent.model ?? "",
      reasoning_effort: agent.reasoning_effort ?? null,
    },
  });
  const [error, setError] = useState<string>();
  const { dirtyFields, errors } = form.formState;
  const currentValues = form.watch();
  const reasoning = reasoningOptions(models.data?.find(row => row.id === currentValues.model), currentValues.reasoning_effort);
  function selectProfile(model: string) {
    form.setValue("model", model);
    if (currentValues.reasoning_effort && !models.data?.find(row => row.id === model)?.supported_reasoning_efforts?.includes(currentValues.reasoning_effort)) {
      form.setValue("reasoning_effort", null);
    }
  }
  const liveErrors: Partial<Record<keyof typeof currentValues, string>> = {};
  if (Object.values(dirtyFields).some(Boolean)) {
    const parsed = profileSchema.safeParse(currentValues);
    if (!parsed.success) {
      for (const issue of parsed.error.issues) {
        const key = issue.path[0] as keyof typeof currentValues | undefined;
        if (key && dirtyFields[key] && !liveErrors[key]) {
          liveErrors[key] = issue.message;
        }
      }
    }
  }
  const hasErrors = Object.keys(errors).length > 0 || Object.keys(liveErrors).length > 0;

  async function save(values: Omit<AssistantAgentProfile, "access_mode_override" | "channel_checking_notice">) {
    setError(undefined);
    const dirty = dirtyFields;
    try {
      // Only what changed; an emptied display name or persona clears it.
      await update.mutateAsync({
        id: agent.id,
        ...(dirty.name && !nyxbot ? { name: values.name } : {}),
        ...(dirty.display_name ? { display_name: values.display_name } : {}),
        ...(dirty.description ? { description: values.description } : {}),
        ...(dirty.persona ? { persona: values.persona } : {}),
        ...(dirty.voice_instructions ? { voice_instructions: values.voice_instructions } : {}),
        ...(dirty.model ? { model: values.model } : {}),
        ...(dirty.reasoning_effort ? { reasoning_effort: values.reasoning_effort } : {}),
      });
      form.reset(values, { keepDirtyValues: false });
    } catch (cause) {
      setError(errorMessage(cause, "Could not save. Try again."));
    }
  }

  return (
    <section aria-label={translateUi("Profile")} className="space-y-3">
      <Form {...form}>
        <form
          aria-label={translateUi("Profile")}
          noValidate
          onSubmit={form.handleSubmit(save)}
          className="space-y-3"
        >
          <GroupedList
            title={translateUi("Profile")}
            footer={
              error ? (
                <p role="alert" className="text-destructive">
                  {translateUi(error)}
                </p>
              ) : undefined
            }
          >
            {nyxbot ? null : (
              <FormField
                control={form.control}
                name="name"
                render={({ field, fieldState }) => (
                  <GroupedRow search={{ id: "profile-name", title: translateUi("Name"), breadcrumb: translateUi("Overview") + " › " + translateUi("Profile"), keywords: String(field.value ?? "") }} asChild className="grouped-field">
                    <FormItem>
                      <FormLabel data-label-size="assistant" className="!text-foreground">{translateUi("Name")}</FormLabel>
                      <FormControl>
                        <GroupedInput
                          maxLength={32}
                          disabled={readOnly}
                          aria-invalid={Boolean(fieldState.error || liveErrors.name)}
                          {...field}
                          onChange={(event) =>
                            field.onChange(event.target.value.toLowerCase())
                          }
                        />
                      </FormControl>
                      <FormDescription className="basis-full type-secondary text-text-tertiary">{translateUi("The @handle used in groups and by NyxBot.")}</FormDescription>
                      <FormMessage role="alert" className="basis-full text-13">
                        {liveErrors.name ? translateUi(liveErrors.name) : undefined}
                      </FormMessage>
                    </FormItem>
                  </GroupedRow>
                )}
              />
            )}
            <FormField
              control={form.control}
              name="display_name"
              render={({ field, fieldState }) => (
                <GroupedRow search={{ id: "profile-display_name", title: translateUi("Display name"), breadcrumb: translateUi("Overview") + " › " + translateUi("Profile"), keywords: String(field.value ?? "") }} asChild className="grouped-field">
                  <FormItem>
                    <FormLabel data-label-size="assistant" className="!text-foreground">{translateUi("Display name")}</FormLabel>
                    <FormControl>
                      <GroupedInput
                        maxLength={ASSISTANT_AGENT_DISPLAY_NAME_MAX}
                        disabled={readOnly}
                        autoComplete="off"
                        placeholder={nyxbot ? translateUi("NyxBot") : agent.name}
                        aria-invalid={Boolean(fieldState.error || liveErrors.display_name)}
                        {...field}
                      />
                    </FormControl>
                    <FormDescription className="basis-full type-secondary text-text-tertiary">{translateUi("Shown instead of ")}{nyxbot ? translateUi("NyxBot") : translateUi("@{{name}}", { name: agent.name })}{translateUi(". Leave empty to use it. ")}</FormDescription>
                    <FormMessage role="alert" className="basis-full text-13">
                      {liveErrors.display_name ? translateUi(liveErrors.display_name) : undefined}
                    </FormMessage>
                  </FormItem>
                </GroupedRow>
              )}
            />
            {advancedControls && (
              <FormField
                control={form.control}
                name="model"
                render={({ field }) => (
                  <GroupedRow search={{ id: "profile-model", title: translateUi("Model"), breadcrumb: translateUi("Overview") + " › " + translateUi("Profile"), keywords: `${field.value ?? ""} ${models.data?.filter((model) => model.id === field.value).map(modelDisplayName).join(" ") ?? ""}` }} asChild className="grouped-field">
                    <FormItem>
                      <FormLabel data-label-size="assistant" className="!text-foreground">{translateUi("Model")}</FormLabel>
                      <ModelSelect
                        grouped
                        label={translateUi("Agent model")}
                        agentId={agent.id}
                        value={field.value}
                        disabled={readOnly}
                        onChange={selectProfile}
                      />
                      {models.ownProviders && !readOnly && <>
                        <Button type="button" variant="ghost" onClick={() => setOwnOpen(true)}>{translateUi("Use your own key")}</Button>
                        <OwnModels providers={models.ownProviders} open={ownOpen} onClose={() => setOwnOpen(false)} onPick={selectProfile} />
                      </>}
                      <FormDescription className="basis-full type-secondary text-text-tertiary">{translateUi("Used by this agent's new threads. Each thread can switch from its composer.")}</FormDescription>
                      <FormMessage role="alert" className="basis-full text-13" />
                    </FormItem>
                  </GroupedRow>
                )}
              />
            )}
            {advancedControls && reasoning && (
              <FormField control={form.control} name="reasoning_effort" render={({ field }) => (
                <GroupedRow asChild className="grouped-field">
                  <FormItem>
                    <FormLabel data-label-size="assistant" className="!text-foreground">{translateUi("Reasoning")}</FormLabel>
                    <ReasoningSelect grouped reasoning={reasoning} onChange={field.onChange}
                      disabled={readOnly || models.isError || update.isPending} />
                  </FormItem>
                </GroupedRow>
              )} />
            )}
            <FormField
              control={form.control}
              name="description"
              render={({ field, fieldState }) => (
                <GroupedRow search={{ id: "profile-description", title: translateUi("Instructions"), breadcrumb: translateUi("Overview") + " › " + translateUi("Profile"), keywords: `Role purpose notes description ${field.value ?? ""}` }} asChild className="grouped-field">
                  <FormItem>
                    <FormLabel data-label-size="assistant" className="!text-foreground">{translateUi("Instructions")}</FormLabel>
                    <FormControl>
                      <GroupedTextarea
                        className="min-h-20"
                        maxLength={2048}
                        disabled={readOnly}
                        aria-invalid={Boolean(fieldState.error || liveErrors.description)}
                        placeholder={
                          nyxbot
                            ? translateUi("How NyxBot should work with you (optional).")
                            : undefined
                        }
                        {...field}
                      />
                    </FormControl>
                    <FormDescription className="basis-full type-secondary text-text-tertiary">{nyxbot ? translateUi("How this agent should work with you. Memory keeps facts and preferences; Skills provide reusable procedures.") : translateUi("Define this specialist’s role, purpose and working instructions. Memory keeps facts and preferences; Skills provide reusable procedures.")}</FormDescription>
                    <FormMessage role="alert" className="basis-full text-13">
                      {liveErrors.description ? translateUi(liveErrors.description) : undefined}
                    </FormMessage>
                  </FormItem>
                </GroupedRow>
              )}
            />
          </GroupedList>
          <GroupedList title={translateUi("Tone and style")} search={false}>
            <FormField
              control={form.control}
              name="persona"
              render={({ field, fieldState }) => (
                <GroupedRow search={{ id: "profile-persona", title: translateUi("Tone and style"), breadcrumb: "Overview", keywords: `Persona personality communication ${field.value ?? ""}` }} asChild className="grouped-field">
                  <FormItem>
                    <FormLabel data-label-size="assistant" className="!text-foreground">{translateUi("Tone and style")}</FormLabel>
                    <FormControl>
                      <GroupedTextarea
                        className="min-h-20"
                        maxLength={ASSISTANT_AGENT_PERSONA_MAX}
                        disabled={readOnly}
                        aria-invalid={Boolean(fieldState.error || liveErrors.persona)}
                        placeholder={PERSONA_HINT}
                        {...field}
                      />
                    </FormControl>
                    <FormDescription className="basis-full type-secondary text-text-tertiary">{translateUi("Personality and tone only; it never changes what the agent may do.")}</FormDescription>
                    <FormMessage role="alert" className="basis-full text-13">
                      {liveErrors.persona ? translateUi(liveErrors.persona) : undefined}
                    </FormMessage>
                  </FormItem>
                </GroupedRow>
              )}
            />
          </GroupedList>
          <GroupedList title={translateUi("Call instructions")} search={false}>
            <FormField
              control={form.control}
              name="voice_instructions"
              render={({ field, fieldState }) => (
                <GroupedRow search={{ id: "profile-voice-instructions", title: translateUi("Call instructions"), breadcrumb: "Overview", keywords: `Voice phone device ${field.value ?? ""}` }} asChild className="grouped-field">
                  <FormItem>
                    <FormLabel data-label-size="assistant" className="!text-foreground">{translateUi("Call instructions")}</FormLabel>
                    <FormControl>
                      <GroupedTextarea
                        className="min-h-20"
                        maxLength={ASSISTANT_AGENT_VOICE_INSTRUCTIONS_MAX}
                        disabled={readOnly}
                        aria-invalid={Boolean(fieldState.error || liveErrors.voice_instructions)}
                        placeholder={translateUi("How to handle calls and use connected services (optional).")}
                        {...field}
                      />
                    </FormControl>
                    <FormDescription className="basis-full type-secondary text-text-tertiary">{translateUi("Guidance for this Bot across all voice clients and connected services. Applies to new calls using its existing permissions.")}</FormDescription>
                    <FormMessage role="alert" className="basis-full text-13">
                      {liveErrors.voice_instructions ? translateUi(liveErrors.voice_instructions) : undefined}
                    </FormMessage>
                  </FormItem>
                </GroupedRow>
              )}
            />
          </GroupedList>
          {deviceVoice && navigate ? <GroupedList><GroupedDisclosure onClick={() => void navigate("device-voice")}>{translateUi("Set up optional Device voice")}</GroupedDisclosure></GroupedList> : null}
          {readOnly ? null : (
            <GroupedFormActions
          changes={() => describeChanges(form.formState.defaultValues, form.getValues(), [{ key: "name", label: translateUi("Name") }, { key: "display_name", label: translateUi("Display name") }, { key: "description", label: translateUi("Instructions") }, { key: "persona", label: translateUi("Tone and style") }, { key: "voice_instructions", label: translateUi("Call instructions") }, { key: "model", label: translateUi("Model"), format: (value) => models.data?.find((model) => model.id === value) ? modelDisplayName(models.data.find((model) => model.id === value)!) : value ? String(value) : translateUi("Default model") }, { key: "reasoning_effort", label: translateUi("Reasoning"), format: (value) => value ? effortLabel(String(value)) : translateUi("Use model default") }])}
              label={translateUi("profile")}
              dirty={form.formState.isDirty}
              pending={update.isPending}
              disabled={hasErrors}
              saveLabel={translateUi("Save")}
              save={form.handleSubmit(save)}
              discard={() => {
                form.reset(undefined, { keepDirtyValues: false });
                setError(undefined);
              }}
            />
          )}
        </form>
      </Form>
    </section>
  );
}

function ApprovalBehaviorForm({ agent }: { readonly agent: AssistantAgent }) {
  useUiTranslation();
  const workspace = useNyxBotSettings();
  const workspaceMode = workspace.data?.access_mode;
  const readOnly = agent.status === "destroyed" || agent.can_maintain === false;
  const update = useUpdateNyxBotAgent();
  const [error, setError] = useState<string>();
  const form = useAppForm<Pick<AssistantAgentProfile, "access_mode_override">>({
    resolver: zodResolver(
      assistantAgentProfileSchema(agent.kind).pick({
        access_mode_override: true,
      }),
    ),
    resetOptions: { keepDirtyValues: true },
    values: { access_mode_override: agent.access_mode_override ?? null },
  });
  const save = form.handleSubmit(async (values) => {
    setError(undefined);
    try {
      await update.mutateAsync({ id: agent.id, ...values });
      form.reset(values, { keepDirtyValues: false });
    } catch (cause) {
      setError(errorMessage(cause, "Could not save. Try again."));
    }
  });
  return (
    <Form {...form}>
      <form
        aria-label={translateUi("Approval behavior")}
        onSubmit={save}
        className="space-y-3"
      >
        <GroupedList
          title={translateUi("Approval behavior")}
          search={false}
          footer={
            <>
              <p>
                {translateUi(
                  "Controls when this agent asks before acting within its service and machine permissions. It does not grant more capabilities.",
                )}
              </p>
              <p>
                {form.watch("access_mode_override") == null
                  ? translateUi("Source: workspace setting")
                  : translateUi("Source: agent override")}
              </p>
              {workspace.error && form.watch("access_mode_override") == null ? (
                <Button
                  type="button"
                  variant="ghost"
                  onClick={() => void workspace.refetch()}
                >
                  {translateUi("Retry workspace setting")}
                </Button>
              ) : null}
              {error ? (
                <p role="alert" className="text-destructive">
                  {translateUi(error)}
                </p>
              ) : null}
            </>
          }
        >
          <FormField
            control={form.control}
            name="access_mode_override"
            render={({ field }) => (
              <GroupedRow
                search={{
                  id: "profile-access_mode_override",
                  title: translateUi("Approval behavior"),
                  breadcrumb: "Access",
                  keywords: `approvals permissions ask before acting ${field.value ? ACCESS_MODE_LABEL[field.value] : `Workspace setting ${workspaceMode ? ACCESS_MODE_LABEL[workspaceMode] : ""}`}`,
                }}
                asChild
                className="!flex-row !flex-wrap !items-center !gap-3"
              >
                <FormItem>
                  <FormLabel className="mr-auto text-foreground">
                    {translateUi("Approval behavior")}
                  </FormLabel>
                  <Select
                    value={field.value ?? INHERIT}
                    disabled={readOnly}
                    onValueChange={(value) =>
                      field.onChange(
                        value === INHERIT
                          ? null
                          : nyxAgentAccessModeSchema.parse(value),
                      )
                    }
                  >
                    <FormControl>
                      <GroupedSelectTrigger
                        aria-label={translateUi("Agent approval behavior")}
                      >
                        <SelectValue />
                      </GroupedSelectTrigger>
                    </FormControl>
                    <SelectContent>
                      <SelectItem value={INHERIT}>
                        {translateUi("Workspace setting")}
                        {workspaceMode
                          ? translateUi(" ({{value}})", {
                              value: ACCESS_MODE_LABEL[workspaceMode],
                            })
                          : ""}
                      </SelectItem>
                      {nyxAgentAccessModeSchema.options.map((option) => (
                        <SelectItem key={option} value={option}>
                          {ACCESS_MODE_LABEL[option]}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                  <FormDescription className="basis-full type-secondary text-text-tertiary">
                    {field.value != null || workspaceMode
                      ? translateUi(
                          ACCESS_MODE_DESCRIPTION[
                            effectiveAccessMode(workspaceMode, field.value)
                          ],
                        )
                      : workspace.isPending
                        ? translateUi("Loading workspace approval behavior…")
                        : translateUi(
                            "Workspace approval behavior is unavailable. Retry to see the effective setting.",
                          )}
                  </FormDescription>
                  <GroupedFooter>
                    <FormMessage />
                  </GroupedFooter>
                </FormItem>
              </GroupedRow>
            )}
          />
        </GroupedList>
        {!readOnly ? (
          <GroupedFormActions
            label={translateUi("Approval behavior")}
            dirty={form.formState.isDirty}
            pending={update.isPending}
            save={save}
            discard={() => {
              form.reset(undefined, { keepDirtyValues: false });
              setError(undefined);
            }}
            changes={() =>
              describeChanges(form.formState.defaultValues, form.getValues(), [
                {
                  key: "access_mode_override",
                  label: translateUi("Approval behavior"),
                  format: labelValue(ACCESS_MODE_LABEL, translateUi("Workspace setting")),
                },
              ])
            }
          />
        ) : null}
      </form>
    </Form>
  );
}

function ChannelProgressForm({
  agent,
  container,
  breadcrumb,
}: {
  readonly agent: AssistantAgent;
  readonly container: HTMLElement | null;
  readonly breadcrumb: string;
}) {
  useUiTranslation();
  const readOnly = agent.status === "destroyed" || agent.can_maintain === false;
  const update = useUpdateNyxBotAgent();
  const [error, setError] = useState<string>();
  const form = useAppForm<
    Pick<AssistantAgentProfile, "channel_checking_notice">
  >({
    resolver: zodResolver(
      assistantAgentProfileSchema(agent.kind).pick({
        channel_checking_notice: true,
      }),
    ),
    resetOptions: { keepDirtyValues: true },
    values: { channel_checking_notice: agent.channel_checking_notice ?? false },
  });
  const save = form.handleSubmit(async (values) => {
    setError(undefined);
    try {
      await update.mutateAsync({ id: agent.id, ...values });
      form.reset(values, { keepDirtyValues: false });
    } catch (cause) {
      setError(errorMessage(cause, "Could not save. Try again."));
    }
  });
  return container
    ? createPortal(
        <Form {...form}>
          <form
            aria-label={translateUi("Channel progress reply")}
            onSubmit={save}
            className="space-y-3"
          >
            <GroupedList
              title={translateUi("Channel progress reply")}
              search={false}
              footer={
                error ? (
                  <p role="alert" className="text-destructive">
                    {translateUi(error)}
                  </p>
                ) : undefined
              }
            >
              <FormField
                control={form.control}
                name="channel_checking_notice"
                render={({ field }) => (
                  <GroupedRow
                    search={{
                      id: "profile-channel_checking_notice",
                      title: translateUi("Channel progress reply"),
                      breadcrumb,
                      keywords: field.value ? "On" : "Off",
                    }}
                    asChild
                    className="grouped-field"
                  >
                    <FormItem>
                      <div className="flex items-center justify-between gap-3">
                        <FormLabel className="text-foreground">
                          {translateUi("Channel progress reply")}
                        </FormLabel>
                        <FormControl>
                          <Switch
                            checked={field.value ?? false}
                            onCheckedChange={field.onChange}
                            disabled={readOnly}
                          />
                        </FormControl>
                      </div>
                      <FormDescription className="basis-full type-secondary text-text-tertiary">
                        {translateUi(
                          "Applies across this agent’s channels. When a turn has run for at least five seconds and external work has been observed, send a short progress reply; the completed answer follows in the same chat. Skill reads and tool discovery do not trigger it.",
                        )}
                      </FormDescription>
                    </FormItem>
                  </GroupedRow>
                )}
              />
            </GroupedList>
            {!readOnly ? (
              <GroupedFormActions
                label={translateUi("Channel progress reply")}
                dirty={form.formState.isDirty}
                pending={update.isPending}
                save={save}
                discard={() => {
                  form.reset(undefined, { keepDirtyValues: false });
                  setError(undefined);
                }}
                changes={() =>
                  describeChanges(
                    form.formState.defaultValues,
                    form.getValues(),
                    [
                      {
                        key: "channel_checking_notice",
                        label: translateUi("Channel progress reply"),
                      },
                    ],
                  )
                }
              />
            ) : null}
          </form>
        </Form>,
        container,
      )
    : null;
}

function ApprovalSummary({ agent }: { readonly agent: AssistantAgent }) {
  useUiTranslation();
  const navigate = useContext(DrawerNavigationContext);
  const workspace = useNyxBotSettings();
  const mode = agent.access_mode_override ?? workspace.data?.access_mode;
  return (
    <GroupedDisclosure
      onClick={() => void navigate?.("profile-access_mode_override")}
    >
      <span className="block">
        {translateUi("Approval behavior")}:{" "}
        {mode
          ? ACCESS_MODE_LABEL[mode]
          : workspace.isPending
            ? translateUi("Loading…")
            : translateUi("Unavailable")}
        <span className="block type-secondary text-text-tertiary">
          {agent.access_mode_override == null
            ? translateUi("Source: workspace setting")
            : translateUi("Source: agent override")}
        </span>
      </span>
    </GroupedDisclosure>
  );
}

function guestApprovalReason(reason: string) {
  switch (reason) {
    case "writes_only": return translateUi("Writes only");
    case "all_requests": return translateUi("All requests");
    case "service_rule": return translateUi("Service approval rule");
    case "owner_grant": return translateUi("Only the owner can use this approval");
    default: return translateUi("Approval required");
  }
}

function ReadOnlyGrants({ agent, requestMode }: { readonly agent: AssistantAgent; readonly requestMode?: "denied" | "routed_to_nyxbot" }) {
  const cachedNodes = useNodes({ enabled: false }).data;
  const target = useDrawerSearchTarget({ id: "agent-service-access", title: translateUi("Service and guest access"), breadcrumb: "Access" });
  return (<section ref={target} tabIndex={-1} aria-label={translateUi("Access grants")}>
                                  <GroupedList title={translateUi("Services")}>
                                    {agent.services.map((id) => <GroupedRow key={id} title={id} accessory={agent.org_role === "admin" ? agent.guest_access[id] : undefined} />)}
                                  </GroupedList>
                                  {Boolean(agent.machines?.length) && <GroupedList title={translateUi("Machines")} footer={translateUi("Detailed workspace separation and per-machine capability settings are visible only to maintainers.")}>
                                    {agent.machines?.map((id) => <GroupedRow key={id} title={cachedNodes?.find(node => node.id === id)?.name ?? id} />)}
                                  </GroupedList>}
                                  <section aria-label={translateUi("Access authority")} className="p-4 type-secondary">{accessAuthorityCopy(agent, requestMode)}</section>
                                </section>);
}

function GrantsForm({
  agent,
  requestMode,
}: {
  readonly agent: AssistantAgent;
  readonly requestMode?: "denied" | "routed_to_nyxbot";
}) {
  useUiTranslation();
  const navigate = useContext(DrawerNavigationContext);
  const searchTarget = useDrawerSearchTarget({ id: "agent-service-access", title: translateUi("Service and guest access"), breadcrumb: "Access", keywords: "permissions guest service actions" });
  const orgChannels = useFeature(FEATURE_FLAG.ORG_SPECIALIST_CHANNELS);
  const canManageGuests =
    agent.owner_kind !== "org" || (orgChannels && agent.org_role === "admin");
  const readiness = useGuestReadiness(agent.id, agent.owner_kind !== "org" && !agent.share_role && agent.can_maintain !== false);
  const grants = useSetNyxBotAgentGrants();
  const inventory = useKeys();
  const nodes = useNodes();
  const logins = useSavedLogins("all");
  const serviceName = (id: string) => { const key = inventory.data?.find((key) => key.id === id || key.slug === id); return key?.name || key?.label || id; };
  const readOnly = agent.status === "destroyed" || agent.can_maintain === false;
  const machineAccess = useMachineAccess(agent.id, !readOnly);
  const machineEditing = useFeature(FEATURE_FLAG.MACHINE_CAPABILITIES);
  const machineContexts = useFeature(FEATURE_FLAG.MACHINE_CONTEXTS);
  const canReviewMachines = machineEditing || machineContexts || Boolean(machineAccess.data?.length || machineAccess.error);
  const form = useAppForm<AssistantAgentGrants>({
    resolver: zodResolver(assistantAgentGrantsSchema),
    resetOptions: { keepDirtyValues: true },
    values: {
      services: agent.services,
      machines: agent.machines ?? [],
      logins: agent.logins ?? [],
      account_read: agent.account_read,
      guest_access: agent.guest_access,
    },
  });
  const [error, setError] = useState<string>();
  const services = form.watch("services");
  const { dirtyFields } = form.formState;

  async function save(values: AssistantAgentGrants) {
    setError(undefined);
    // Send only the levels changed here, for services being granted: the
    // server keeps the others, and drops levels of services taken away.
    const changed = Object.fromEntries(
      values.services
        .map((slug) => [slug, values.guest_access[slug] ?? "use"] as const)
        .filter(
          ([slug, level]) => level !== (agent.guest_access[slug] ?? "use"),
        ),
    );
    try {
      await grants.mutateAsync({
        id: agent.id,
        services: values.services,
        ...(dirtyFields.machines ? { machines: values.machines } : {}),
        ...(dirtyFields.logins ? { logins: values.logins } : {}),
        account_read: values.account_read,
        ...(Object.keys(changed).length ? { guest_access: changed } : {}),
      });
      form.reset(values, { keepDirtyValues: false });
    } catch (cause) {
      setError(errorMessage(cause, "Could not save the grants. Try again."));
    }
  }

  return (
    <section ref={searchTarget} id={GRANTS_SECTION_ID} aria-label={translateUi("Access grants")} className="space-y-3">
      <Form {...form}>
        <form
          aria-label={translateUi("Access grants")}
          noValidate
          onSubmit={form.handleSubmit(save)}
          className="space-y-3"
        >
          <FormField
            control={form.control}
            name="services"
            render={({ field }) => (
              <FormItem>
                <ServiceGrantPicker
                  footer={
                    <>
                      <p>{translateUi("Saving replaces the current grants on every thread.")}</p>
                      <section aria-label={translateUi("Access authority")}>
                        {accessAuthorityCopy(agent, requestMode)}
                      </section>
                      {error ? (
                        <p role="alert" className="text-destructive">
                          {translateUi(error)}
                        </p>
                      ) : null}
                    </>
                  }
                  org={agent.owner_kind === "org" ? agent.owner_id : undefined}
                  value={field.value}
                  onChange={field.onChange}
                  disabled={readOnly}
                />
              </FormItem>
            )}
          />
          {(
            ["machines", ...(agent.owner_kind === "org" ? [] : ["logins"])] as (
              | "machines"
              | "logins"
            )[]
          ).map((kind) => (
            <FormField
              key={kind}
              control={form.control}
              name={kind}
              render={({ field }) => (
                <FormItem>
                  <MachineGrantPicker
                    org={
                      agent.owner_kind === "org" ? agent.owner_id : undefined
                    }
                    kind={kind}
                    value={field.value ?? []}
                    onChange={field.onChange}
                    disabled={readOnly}
                    footer={kind === "machines" ? <div className="space-y-2"><p>{translateUi(dirtyFields.machines ? "Save machine assignments first, then review workspace separation and capabilities below." : "Save machine assignments, then review workspace separation and allowed capabilities. Selecting a machine does not by itself make every tool available.")}</p>{navigate && !readOnly && canReviewMachines ? <button type="button" className="type-button underline underline-offset-4" onClick={() => void navigate("agent-machine-access")}>{translateUi("Review machine access")}</button> : null}</div> : <div className="space-y-2"><p>{translateUi("Saved logins work only in Secure browser on assigned machines, never Developer browser. On separated machines, also allow each login under Machine access below.")}</p><Link to="/assistant/machines" search={{ tab: "logins" }}>{translateUi("Manage saved logins")}</Link></div>}
                  />
                </FormItem>
              )}
            />
          ))}
          {services.length && canManageGuests ? (
            <FormField
              control={form.control}
              name="guest_access"
              render={({ field }) => (
                <FormItem>
                  <GuestAccessList
                    footer={<GuestReadiness readiness={readiness.data} />}
                    services={services}
                    value={field.value}
                    onChange={field.onChange}
                    disabled={readOnly}
                  />
                </FormItem>
              )}
            />
          ) : null}
          {agent.owner_kind !== "org" ? (
            <FormField
              control={form.control}
              name="account_read"
              render={({ field }) => (
                <FormItem>
                  <GroupedList
                    title={translateUi("Account")}
                    footer={
                      <>
                        {!services.length ? (
                          <GuestReadiness readiness={readiness.data} />
                        ) : null}
                        <p>{translateUi("Look up keys, services and nodes; never change them.")}</p>
                      </>
                    }
                  >
                    <GroupedRow search={{ id: "account-read", title: translateUi("Read my account"), breadcrumb: translateUi("Access") + " › " + translateUi("Account"), keywords: field.value ? "On" : "Off" }}>
                      <div className="mr-auto">
                        <FormLabel data-label-size="assistant" className="text-foreground">{translateUi("Read my account")}</FormLabel>
                      </div>
                      <FormControl>
                        <Switch
                          checked={field.value}
                          disabled={readOnly}
                          onCheckedChange={field.onChange}
                        />
                      </FormControl>
                    </GroupedRow>
                  </GroupedList>
                </FormItem>
              )}
            />
          ) : null}
          {readOnly ? null : (
            <GroupedFormActions
          changes={() => [...describeChanges(form.formState.defaultValues, form.getValues(), [{ key: "services", label: translateUi("Services"), list: (value) => changeList(value).map(serviceName) }, { key: "machines", label: translateUi("Machines"), list: (value) => changeList(value).map((id) => nodes.data?.find((node) => node.id === id)?.name ?? id) }, { key: "logins", label: translateUi("Saved logins"), list: (value) => changeList(value).map((id) => logins.data?.find((login) => login.id === id)?.label ?? id) }, { key: "account_read", label: translateUi("Read my account") }]), ...recordChanges(form.formState.defaultValues?.guest_access, form.getValues("guest_access"), (key) => `${translateUi("Guest access")} · ${serviceName(key)}`, labelValue(GUEST_ACCESS_LABEL, translateUi("Use but not change or delete")))]}
              label={translateUi("grants")}
              dirty={form.formState.isDirty}
              pending={grants.isPending}
              saveLabel={translateUi("Save grants")}
              save={form.handleSubmit(save)}
              discard={() => {
                form.reset(undefined, { keepDirtyValues: false });
                setError(undefined);
              }}
            />
          )}
        </form>
      </Form>
      {agent.owner_kind === "org" && canManageGuests && !readOnly ? (
        <OrgGuestGrantsAdoption agentId={agent.id} disabled={form.formState.isDirty || grants.isPending} />
      ) : null}
    </section>
  );
}

const GUEST_ACCESS_LABEL: Record<AssistantGuestAccess, string> = {
  get read() { return translateUi("Look things up only"); },
  get use() { return translateUi("Use, but not change or delete"); },
  get all() { return translateUi("Everything this agent can do"); },
};

/**
 * What people other than you may do with each granted service when they talk
 * to this agent in a group or shared chat. Anything behind your approval
 * stays yours at every level.
 */
function GuestAccessList({
  services,
  value,
  onChange,
  disabled,
  footer,
}: {
  readonly services: readonly string[];
  readonly value: Record<string, AssistantGuestAccess>;
  readonly onChange: (value: Record<string, AssistantGuestAccess>) => void;
  readonly disabled?: boolean;
  readonly footer?: React.ReactNode;
}) {
  useUiTranslation();
  return (
    <GroupedList
      title={translateUi("What others in its chats may do")}
      footer={
        <>{translateUi("For people other than you in the agent’s group and shared chats. “Use” lets them look things up, create and act (send a message, turn a light on), but not change or delete what already exists. Anything behind your approval stays yours. You can also ask NyxBot to change this.")}{footer}
        </>
      }
    >
      <div role="list" aria-label={translateUi("Guest access")}>
        {services.map((slug) => {
          const id = `guest-access-${slug}`;
          return (
            <GroupedRow key={slug} role="listitem" search={{ id: `guest-${slug}`, title: slug, breadcrumb: translateUi("Access") + " › " + translateUi("Guest access"), keywords: GUEST_ACCESS_LABEL[value[slug] ?? "use"] }}>
              <Label
                htmlFor={id}
                className="min-w-0 flex-1 break-words text-foreground"
              >
                {slug}
              </Label>
              <Select
                value={value[slug] ?? "use"}
                disabled={disabled}
                onValueChange={(level) =>
                  onChange({ ...value, [slug]: level as AssistantGuestAccess })
                }
              >
                <GroupedSelectTrigger id={id} className="max-w-full">
                  <SelectValue />
                </GroupedSelectTrigger>
                <SelectContent>
                  {(
                    Object.keys(GUEST_ACCESS_LABEL) as AssistantGuestAccess[]
                  ).map((level) => (
                    <SelectItem key={level} value={level}>
                      {GUEST_ACCESS_LABEL[level]}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </GroupedRow>
          );
        })}
      </div>
    </GroupedList>
  );
}

function MemoryList({
  agent,
  memory,
}: {
  readonly agent: AssistantAgent;
  readonly memory: readonly AssistantAgentMemoryNote[];
}) {
  useUiTranslation();
  const forget = useForgetNyxBotMemory();
  const [error, setError] = useState<string>();
  const name = agentTitle(agent);
  const remember = useRememberNyxBotMemory();
  const memoryForm = useAppForm<{ text: string }>({
    resolver: zodResolver(assistantMemoryNoteSchema),
    defaultValues: { text: "" },
  });
  const [editing, setEditing] = useState<string>();
  async function saveNote({ text }: { text: string }) {
    setError(undefined);
    try {
      await remember.mutateAsync({
        agentId: agent.id,
        text,
        replaceId: editing,
      });
      memoryForm.reset({ text: "" });
      setEditing(undefined);
    } catch (cause) {
      setError(errorMessage(cause, "Could not save this note. Try again."));
    }
  }

  async function remove(note: AssistantAgentMemoryNote) {
    setError(undefined);
    try {
      await forget.mutateAsync({ agentId: agent.id, noteId: note.id });
    } catch (cause) {
      setError(errorMessage(cause, "Could not forget this note. Try again."));
    }
  }

  return (
    <section aria-label={translateUi("Agent memory")} className="space-y-6">
      <p className="px-4 type-secondary text-text-tertiary">{translateUi("Memory keeps facts and preferences across chats. Use Instructions for working behavior and Skills for reusable procedures.")}</p>
      {agent.status !== "destroyed" ? (
        <form
          aria-label={
            agent.owner_kind === "org" ? translateUi("Shared memory") : translateUi("Memory note")
          }
          onSubmit={memoryForm.handleSubmit(saveNote)}
          className="space-y-2"
        >
          <GroupedList
            title={editing ? translateUi("Edit note") : translateUi("Add a note")}
            footer={
              <>
                <p>
                  {agent.owner_kind === "org"
                    ? translateUi("Shared organization memory. Never save private member content here.")
                    : translateUi("What {{value1}} remembers across its threads and chat apps.", { value1: name })}
                </p>
                {error ? (
                  <p role="alert" className="text-destructive">
                    {translateUi(error)}
                  </p>
                ) : null}
                {memoryForm.formState.errors.text ? (
                  <p
                    id="memory-error"
                    role="alert"
                    className="text-destructive"
                  >
                    {memoryForm.formState.errors.text.message}
                  </p>
                ) : null}
              </>
            }
          >
            <GroupedRow search={{ id: "memory-note", title: translateUi(editing ? "Edit note" : "Add a note"), breadcrumb: "Memory", keywords: memoryForm.watch("text") }} className="grouped-field">
              <Label
                htmlFor="shared-memory-note"
              >
                {editing
                  ? translateUi("Edit shared note")
                  : agent.owner_kind === "org"
                    ? translateUi("Add shared note")
                    : translateUi("Note")}
              </Label>
              <GroupedTextarea
                id="shared-memory-note"
                className="min-h-20"
                maxLength={ASSISTANT_MEMORY_NOTE_MAX}
                aria-invalid={!!memoryForm.formState.errors.text}
                aria-describedby={
                  memoryForm.formState.errors.text ? "memory-error" : undefined
                }
                {...memoryForm.register("text")}
              />
            </GroupedRow>
          </GroupedList>
          <GroupedFormActions
            changes={() => describeChanges(memoryForm.formState.defaultValues, memoryForm.getValues(), [{ key: "text", label: translateUi("Note") }])}
            label={translateUi("memory note")}
            dirty={memoryForm.formState.isDirty}
            pending={remember.isPending}
            disabled={!memoryForm.watch("text").trim()}
            saveLabel={
              agent.owner_kind === "org" ? translateUi("Save shared note") : translateUi("Save note")
            }
            save={memoryForm.handleSubmit(saveNote)}
            discard={() => {
              memoryForm.reset({ text: "" });
              setEditing(undefined);
              setError(undefined);
            }}
          />
        </form>
      ) : null}
      {memory.length ? (
        <GroupedList
          title={translateUi("Notes")}
          footer={
            agent.status === "destroyed" ? (
              <>
                <p>
                  {agent.owner_kind === "org"
                    ? translateUi("Shared organization memory. Never save private member content here.")
                    : translateUi("What {{value1}} remembers across its threads and chat apps.", { value1: name })}
                </p>
                {error ? (
                  <p role="alert" className="text-destructive">
                    {translateUi(error)}
                  </p>
                ) : null}
              </>
            ) : undefined
          }
        >
          <div role="list" aria-label={translateUi("{{value1}} memory", { value1: name })}>
            {memory.map((note) => (
              <GroupedRow search={{ id: `memory-${note.id}`, title: note.text, breadcrumb: "Memory" }} key={note.id} role="listitem" className="items-start">
                <div className="min-w-0 flex-1 space-y-0.5">
                  <p className="whitespace-pre-wrap break-words text-14 text-foreground">
                    {note.text}
                  </p>
                  <p className="font-mono type-secondary text-text-tertiary">
                    {formatDateTime(note.updated_at)}
                  </p>
                </div>
                {agent.owner_kind === "org" && agent.status !== "destroyed" ? (
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => {
                      setEditing(note.id);
                      memoryForm.reset({ text: note.text });
                    }}
                  >{translateUi("Edit note")}</Button>
                ) : null}
                <Button
                  size="icon"
                  variant="ghost"
                  className="shrink-0"
                  aria-label={translateUi("Forget: {{value1}}", { value1: note.text.slice(0, 60) })}
                  disabled={forget.isPending || agent.status === "destroyed"}
                  onClick={() => void remove(note)}
                >
                  <Trash2 />
                </Button>
              </GroupedRow>
            ))}
          </div>
        </GroupedList>
      ) : (
        <GroupedList
          title={translateUi("Notes")}
          footer={
            agent.status === "destroyed"
              ? agent.owner_kind === "org"
                ? translateUi("Shared organization memory. Never save private member content here.")
                : translateUi("What {{value1}} remembers across its threads and chat apps.", { value1: name })
              : undefined
          }
        >
          <GroupedRow title={translateUi("Nothing remembered yet.")} />
        </GroupedList>
      )}
    </section>
  );
}

function Lifecycle({
  agent,
  onDeleted,
}: {
  readonly agent: AssistantAgent;
  readonly onDeleted: () => void;
}) {
  useUiTranslation();
  const userId = useAuthStore((state) => state.user?.id);
  const queryClient = useQueryClient();
  const destroy = useDestroyNyxBotAgent();
  const remove = useDeleteNyxBotAgent();
  const [confirm, setConfirm] = useState<"destroy" | "delete">();
  const [error, setError] = useState<string>();
  const destroyed = agent.status === "destroyed";
  const pending = destroy.isPending || remove.isPending;

  async function run() {
    setError(undefined);
    try {
      if (confirm === "destroy") {
        await destroy.mutateAsync(agent.id);
        // Its open threads become read-only.
        await queryClient.invalidateQueries({ queryKey: nyxBotQueryKeys.root(userId) });
      } else {
        await remove.mutateAsync(agent.id);
        nyxAgentTransport.forgetAgent(agent.id);
        onDeleted();
      }
      setConfirm(undefined);
    } catch (cause) {
      setError(errorMessage(cause, "That did not work. Try again."));
    }
  }

  return (
    <GroupedList
      title={translateUi("Danger zone")}
      aria-label={translateUi("Danger zone")}
      footer={
        destroyed
          ? translateUi("{{value1}} was destroyed{{value2}}. Deleting removes it and all of its threads for good.", { value1: agentTitle(agent), value2: agent.destroyed_at ? ` on ${formatDateTime(agent.destroyed_at)}` : "" })
          : translateUi("Stops its work, revokes its access and disconnects its channel bots. Its threads stay readable.")
      }
    >
      <GroupedRow search={{ id: "lifecycle", title: translateUi(destroyed ? "Delete permanently" : "Destroy"), breadcrumb: "Overview" }} asChild interactive className="text-destructive">
        <button
          type="button"
          onClick={() => {
            setError(undefined);
            setConfirm(destroyed ? "delete" : "destroy");
          }}
        >
          {destroyed ? translateUi("Delete permanently") : translateUi("Destroy")}
        </button>
      </GroupedRow>
      <Dialog
        open={confirm !== undefined}
        onOpenChange={(open) => {
          if (!open && !pending) setConfirm(undefined);
        }}
      >
        <DialogContent className="md:max-w-md">
          <DialogHeader>
            <DialogTitle>
              {confirm === "delete"
                ? translateUi("Delete {{value1}} permanently?", { value1: agentTitle(agent) })
                : translateUi("Destroy {{value1}}?", { value1: agentTitle(agent) })}
            </DialogTitle>
            <DialogDescription>
              {confirm === "delete"
                ? translateUi("The agent, its memory and every thread with it are deleted. This cannot be undone.")
                : translateUi("Any running turn stops, its access is revoked and its channel bots are disconnected. Its threads stay here, read-only. This cannot be undone.")}
            </DialogDescription>
          </DialogHeader>
          {error ? (
            <p role="alert" className="text-14 text-destructive">
              {translateUi(error)}
            </p>
          ) : null}
          <DialogFooter>
            <Button
              variant="ghost"
              disabled={pending}
              onClick={() => setConfirm(undefined)}
            >{translateUi("Cancel")}</Button>
            <Button
              variant="destructive"
              isLoading={pending}
              onClick={() => void run()}
            >
              {confirm === "delete" ? translateUi("Delete permanently") : translateUi("Destroy")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </GroupedList>
  );
}
