import { watchAssistantSession } from "@/lib/assistant/account-session";
import { getAssistantIdentityRevision, subscribeAssistantIdentity } from "@/lib/assistant/identity";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { navigateWithBuildUpdate } from "@/lib/build-update-navigation";
import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useSyncExternalStore,
  type ComponentType,
  type LazyExoticComponent,
} from "react";
import { useNavigate, useRouterState } from "@tanstack/react-router";
import { toast } from "sonner";
import { AssistantShell } from "@/components/assistant/assistant-shell";
import { AssistantEngineSidebar } from "@/components/assistant/assistant-engine-sidebar";
import { useDirectAssistantChat } from "@/hooks/use-assistant-direct";
import { useFeature } from "@/hooks/use-feature-flag";
import {
  assistantChatSurface,
  isDirectConversationId,
} from "@/lib/assistant/conversation-ids";
import { directAssistantTransport } from "@/lib/assistant/direct-transport";
import { nyxAgentTransport } from "@/lib/assistant/nyxagent-transport";
import { parseAssistantSearch } from "@/lib/assistant/search";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { ASSISTANT_CONTENT_WIDTH } from "@/components/assistant/ui/surfaces";
import { cn } from "@/lib/utils";
import { useAuthStore } from "@/stores/auth-store";

import {
  ApprovalsView,
  AssistantLearnPage,
  AutomationsPage,
  MachinePairPage,
  MachineSetupPage,
  MachinesPage,
  WorkspacesPage,
  WorkspaceSharePage,
  WorkspaceAgentPage,
  PluginsView,
  scheduleWorkspacePrefetch,
} from "@/lib/assistant/workspace-views";

import { UnavailableChat } from "@/components/assistant/unavailable-chat";

const loadChat = () => import("@/components/assistant/assistant-chat-page");
const WorkspaceRequestPage = lazy(() => import("@/components/assistant/workspace-request"));
const DirectAssistantChatPage = lazy(async () => ({ default: (await loadChat()).DirectAssistantChatPage }));
const NyxAgentAssistantChatPage = lazy(async () => ({ default: (await loadChat()).NyxAgentAssistantChatPage }));
const SkillTemplateChat = lazy(() => import("@/components/assistant/skill-template-chat").then((module) => ({ default: module.SkillTemplateChat })));
const AssistantCmaSandboxesPage = lazy(() => import("./assistant-cma-sandboxes").then((module) => ({ default: module.AssistantCmaSandboxesPage })));
const AssistantCmaSandboxDetailPage = lazy(() => import("./assistant-cma-sandbox-detail").then((module) => ({ default: module.AssistantCmaSandboxDetailPage })));
const AssistantCmaAgentPage = lazy(() => import("./assistant-cma-agent").then((module) => ({ default: module.AssistantCmaAgentPage })));

const MockScenariosAction = import.meta.env.DEV
  ? lazy(() =>
      import("@/components/assistant/mock-scenarios-action").then((module) => ({
        default: module.MockScenariosAction,
      })),
    )
  : null;

const AssistantHttpFixturePage = import.meta.env.DEV
  ? lazy(() =>
      import("@/components/assistant/assistant-http-fixture-page").then(
        (module) => ({ default: module.AssistantHttpFixturePage }),
      ),
    )
  : null;

const AssistantHttpFixtureBoundary = import.meta.env.DEV
  ? lazy(() =>
      import("@/components/assistant/assistant-http-fixture-page").then(
        (module) => ({ default: module.AssistantHttpFixtureBoundary }),
      ),
    )
  : null;

type ScenarioActionComponent =
  | ComponentType
  | LazyExoticComponent<ComponentType>;

export function AssistantHeaderActions({
  scenarioAction = MockScenariosAction,
}: {
  readonly scenarioAction?: ScenarioActionComponent | null;
} = {}) {
  useUiTranslation();
  const ScenarioAction = scenarioAction;
  return (
    <>
      {ScenarioAction ? (
        <Suspense fallback={null}>
          <ScenarioAction />
        </Suspense>
      ) : null}
    </>
  );
}

function fixtureMode(): boolean {
  if (import.meta.env.MODE === "test") return true;
  return Boolean(
    import.meta.env.DEV &&
      typeof window !== "undefined" &&
      new URLSearchParams(window.location.search).get("mock") === "1",
  );
}

type WorkspaceView =
  | "learn"
  | "plugins"
  | "approvals"
  | "automations"
  | "machines"
  | "workspaces"
  | "workspace-share"
  | "workspace-agent"
  | "workspace-request"
  | "sandboxes"
  | "sandbox-detail"
  | "cma-agent"
  | "machine-setup"
  | "machine-pair";

const workspaceTitles: Record<WorkspaceView, string> = {
  get learn() { return translateUi("Learn"); },
  plugins: "Plugins",
  approvals: "Approvals",
  automations: "Automations",
  machines: "Machines",
  get workspaces() { return translateUi("Workspaces"); },
  get "workspace-agent"() { return translateUi("Agent details"); },
  get "workspace-request"() { return translateUi("Approvals"); },
  get "workspace-share"() { return translateUi("Workspaces"); },
  sandboxes: "Sandboxes",
  "sandbox-detail": "Sandbox",
  "cma-agent": "Cloud assistant",
  "machine-setup": "Add a machine",
  "machine-pair": "Pair a machine",
};

function workspaceActiveView(view: WorkspaceView) {
  if (view === "workspace-request") return "approvals";
  if (view === "workspace-share" || view === "workspace-agent") return "workspaces";
  if (view === "sandbox-detail" || view === "cma-agent") return "sandboxes";
  return view === "machine-setup" || view === "machine-pair"
    ? "machines"
    : view;
}

function WorkspaceContent({ view }: { readonly view: WorkspaceView }) {
  useUiTranslation();
  return (
    <div
      data-content-scroll=""
      className={`h-full shell-page-content ${view === "cma-agent" ? "overflow-hidden" : "assistant-scroller overflow-y-auto"}`}
      style={{ paddingBottom: "max(2rem, var(--sab))" }}
    >
      <div className={cn(ASSISTANT_CONTENT_WIDTH, view === "cma-agent" && "h-full")}>
      <Suspense
        fallback={
          <p role="status" className="text-14 text-text-tertiary">{translateUi("Loading ")}{workspaceTitles[view]}...
          </p>
        }
      >
        {view === "learn" ? (
          <AssistantLearnPage />
        ) : view === "plugins" ? (
          <PluginsView />
        ) : view === "approvals" ? (
          <ApprovalsView />
        ) : view === "workspace-request" ? (
          <WorkspaceRequestPage />
        ) : view === "automations" ? (
          <AutomationsPage />
        ) : view === "machines" ? (
          <MachinesPage />
        ) : view === "workspaces" ? (
          <WorkspacesPage />
        ) : view === "workspace-share" ? (
          <WorkspaceSharePage />
        ) : view === "workspace-agent" ? (
          <WorkspaceAgentPage />
        ) : view === "sandboxes" ? (
          <AssistantCmaSandboxesPage />
        ) : view === "sandbox-detail" ? (
          <AssistantCmaSandboxDetailPage />
        ) : view === "cma-agent" ? (
          <AssistantCmaAgentPage />
        ) : view === "machine-setup" ? (
          <MachineSetupPage />
        ) : (
          <MachinePairPage />
        )}
      </Suspense>
      </div>
    </div>
  );
}

function AssistantWorkspacePage({
  view,
  directEnabled,
}: {
  readonly view: WorkspaceView;
  readonly directEnabled: boolean;
}) {
  useUiTranslation();
  const navigate = useNavigate();
  const noopAdoption = useCallback(() => undefined, []);
  const directChat = useDirectAssistantChat({
    onConversationAdopted: noopAdoption,
  });
  const conversations = directEnabled ? directChat.conversations : [];

  function createNewChat() {
    void navigateWithBuildUpdate(() => navigate({
      to: "/assistant",
      search: { draft: true },
    }));
  }

  function selectConversation(conversationId: string) {
    void navigateWithBuildUpdate(() => navigate({
      to: "/assistant",
      search: { c: conversationId },
    }));
  }

  async function deleteConversation(conversationId: string) {
    if (!isDirectConversationId(conversationId)) return;
    const turn = directAssistantTransport.getHistorySnapshot(conversationId)?.activeTurn;
    if (turn?.status === "running" || turn?.status === "waiting") return;
    try {
      await directChat.deleteConversation(conversationId);
    } catch (error) {
      toast.error(translateErrorMessage("Could not delete the chat"), {
        description:
          error instanceof Error
            ? error.message
            : "The assistant backend did not respond. Try again.",
      });
      throw error;
    }
  }

  const title = workspaceTitles[view];
  const sidebar = (
    <AssistantEngineSidebar
      conversations={conversations}
      activeConversationId={undefined}
      activeView={workspaceActiveView(view)}
      onNewChat={createNewChat}
      onSelect={selectConversation}
      onDelete={deleteConversation}
    />
  );

  return (
    <AssistantShell
      title={title}
      contentTitle
      sidebar={sidebar}
      headerActions={<AssistantHeaderActions />}
    >
      <WorkspaceContent view={view} />
    </AssistantShell>
  );
}

/**
 * Workspace views for NyxAgent users: the NyxAgent sidebar (agents and
 * groups), and none of the earlier engines' chat lists are fetched.
 */
function NyxAgentWorkspacePage({ view }: { readonly view: WorkspaceView }) {
  useUiTranslation();
  const navigate = useNavigate();
  function openAssistant(search: { c?: string } = {}) {
    void navigateWithBuildUpdate(() => navigate({ to: "/assistant", search: search }));
  }
  return (
    <AssistantShell
      title={workspaceTitles[view]}
      contentTitle
      sidebar={
        <AssistantEngineSidebar
          conversations={[]}
          activeConversationId={undefined}
          activeView={workspaceActiveView(view)}
          onNewChat={() => openAssistant()}
          onSelect={(id) => openAssistant({ c: id })}
          onDelete={(id) => nyxAgentTransport.delete(id)}
        />
      }
    >
      <WorkspaceContent view={view} />
    </AssistantShell>
  );
}

export function AssistantPage(props: { readonly view?: "chat" | WorkspaceView }) {
  const account = useSyncExternalStore(subscribeAssistantIdentity, getAssistantIdentityRevision);
  useLayoutEffect(watchAssistantSession, []);
  useEffect(() => {
    if (props.view !== "plugins") scheduleWorkspacePrefetch();
  }, [props.view]);
  return <AssistantContent key={account} {...props} />;
}

function AssistantContent({
  view = "chat",
}: {
  readonly view?: "chat" | WorkspaceView;
}) {
  useUiTranslation();
  const directEnabled = useFeature(FEATURE_FLAG.DIRECT_CHAT_ENGINE);
  const nyxagentEnabled = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const owner = useAuthStore((state) => state.user?.id);
  const search = useRouterState({
    select: (state) =>
      parseAssistantSearch(state.location.search as Record<string, unknown>),
  });

  if (view !== "chat") {
    const workspace = nyxagentEnabled ? (
      <NyxAgentWorkspacePage view={view} />
    ) : (
      <AssistantWorkspacePage view={view} directEnabled={directEnabled} />
    );
    return AssistantHttpFixtureBoundary && fixtureMode() ? (
      <Suspense fallback={null}>
        <AssistantHttpFixtureBoundary>
          {workspace}
        </AssistantHttpFixtureBoundary>
      </Suspense>
    ) : (
      workspace
    );
  }
  if (search.skill) {
    const chat = <SkillTemplateChat key={`${owner}:${search.skill}:${search.skillSetup}:${nyxagentEnabled}`} slug={search.skill} available={nyxagentEnabled} setupId={search.skillSetup} />;
    return AssistantHttpFixtureBoundary && fixtureMode() ? (
      <Suspense fallback={null}><AssistantHttpFixtureBoundary>{chat}</AssistantHttpFixtureBoundary></Suspense>
    ) : chat;
  }
  if (AssistantHttpFixturePage && fixtureMode()) {
    return (
      <Suspense fallback={null}>
        <AssistantHttpFixturePage />
      </Suspense>
    );
  }
  const surface = assistantChatSurface({
    nyxagentEnabled,
    directEnabled,
    drafting: search.draft === true,
    selectedConversationId: search.c,
  });
  if (surface === "nyxagent") return <NyxAgentAssistantChatPage />;
  if (surface === "direct") {
    return <DirectAssistantChatPage />;
  }
  return <UnavailableChat />;
}
