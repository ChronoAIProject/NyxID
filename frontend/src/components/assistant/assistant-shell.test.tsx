import { useRef, type MouseEventHandler, type ReactNode } from "react";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { TooltipProvider } from "@/components/ui/tooltip";
import { appI18n } from "@/i18n";
import { assistantGroupSchema } from "@/schemas/assistant-nyxagent";
import { useAssistantLayoutStore } from "@/stores/assistant-layout-store";
import { useThemeStore } from "@/stores/theme-store";
import { AssistantShell } from "./assistant-shell";
import { AssistantSidebar } from "./assistant-sidebar";
import { ThreadHeader } from "./nyxbot-agent-panels";
import { MockScenariosAction } from "./mock-scenarios-action";
import { useAuthStore } from "@/stores/auth-store";
import { answerHomeRequest, useHomeRequest } from "@/lib/assistant/composer-focus";
import { CmaSessionContext } from "./cma-session-context";
import { cmaSession } from "@/lib/assistant/cma-session.test-fixtures";
import { initialCmaSession } from "@/lib/assistant/cma-session-api";
import type { CmaOperation } from "@/schemas/cma-operation";

const initialAuth = useAuthStore.getState();
const receipt: CmaOperation = {
  id: "watch",
  turn_id: "turn",
  service_id: cmaSession.connection.id,
  kind: "cma_provisioning",
  operation_id: null,
  agent_id: null,
  idempotency_key: "request",
  status: null,
  phase: null,
  state: "delivered",
  reason: "submission_uncertain",
  monitor_name: "NyxBot",
  created_at: "2026-11-10T10:00:00Z",
  checked_at: null,
};

const viewport = vi.hoisted(() => ({ desktop: true }));
vi.mock("@/hooks/use-media-query", () => ({ useMediaQuery: () => viewport.desktop }));
vi.mock("@/hooks/use-assistant-viewport", () => ({ useAssistantViewport: () => useRef(null) }));
vi.mock("@/hooks/use-scroll-fades", () => ({ useScrollFades: () => {} }));
vi.mock("@/hooks/use-theme", () => ({ useApplyTheme: () => {}, useResolvedTheme: () => "dark" }));
vi.mock("@/hooks/use-feature-flag", () => ({ useFeature: () => true }));
vi.mock("@/hooks/use-account-panel", () => ({ useAccountPanel: () => ({ current: {} }) }));
vi.mock("@/hooks/use-assistant-workspace", () => ({ useAssistantWorkspaceCounts: () => ({}) }));
vi.mock("./cma-agent-panel", () => ({ CmaAgentPanel: ({ agentId, responseId }: { agentId: string; responseId?: string }) =>
  <button data-agent-id={agentId} data-response-id={responseId}>View execution</button>,
}));
vi.mock("./assistant-account-panel", () => ({ AssistantAccountPanel: () => null }));
vi.mock("./offline-banner", () => ({ OfflineBanner: () => null }));
vi.mock("./assistant-search", () => ({ AssistantSearchButton: () => <button aria-label="Search" />, AssistantSearchDialog: () => null }));
vi.mock("./notifications-bell", () => ({ NotificationsBell: () => <button aria-label="Notifications" /> }));
vi.mock("@tanstack/react-router", () => ({
  useRouter: () => ({ subscribe: () => () => {} }),
  Link: ({ children, to, "aria-label": label, onClick }: { children: ReactNode; to: string; "aria-label"?: string; onClick?: MouseEventHandler }) =>
    <a href={to} aria-label={label} onClick={(event) => { event.preventDefault(); onClick?.(event); }}>{children}</a>,
}));

beforeEach(() => {
  useAssistantLayoutStore.setState({ sidebarHidden: false });
});

afterEach(() => useAuthStore.setState(initialAuth, true));

it.each([
  ["zh-CN", "个人团队", "Home 的团队", "隐藏侧边栏", "显示侧边栏", "插件"],
  ["zh-TW", "個人團隊", "Home 的團隊", "隱藏側邊欄", "顯示側邊欄", "外掛程式"],
])("localizes crew headings and sidebar controls in %s", async (language, personal, organization, hide, show, plugins) => {
  viewport.desktop = true;
  await appI18n.changeLanguage(language);
  const crew = assistantGroupSchema.parse({
    id: "nyxg-1", name: "Launch crew", created_at: "2026-12-01T00:00:00Z",
    lead_agent_id: "agent", members: [
      { id: "agent", kind: "specialist", name: "Search", destroyed: false, working: false },
    ],
  });
  const sidebar = (
    <AssistantSidebar
      conversations={[]} activeConversationId={undefined} activeView="learn"
      onNewChat={vi.fn()} onSelect={vi.fn()} onDelete={vi.fn()}
      groups={{
        groups: [crew, { ...crew, id: "nyxg-2", name: "News", owner: { type: "org", id: "org", name: "Home" } }],
        onSelectGroup: vi.fn(), onNewGroup: vi.fn(),
      }}
    />
  );
  const view = render(
    <TooltipProvider>
      <AssistantShell title="Learn" sidebar={sidebar}><p>Learn</p></AssistantShell>
    </TooltipProvider>,
  );
  try {
    expect.soft(screen.queryByText(personal)).toBeVisible();
    expect.soft(screen.queryByText(organization)).toBeVisible();
    const collapse = screen.getByRole("button", { name: hide });
    const region = screen.getByRole("region", { name: personal });
    expect(within(region).getByRole("button", { name: /Launch crew.*Search/ })).toBeVisible();
    expect(within(screen.getByRole("region", { name: organization })).getByText("News")).toBeVisible();
    fireEvent.focus(collapse);
    expect(await screen.findByRole("tooltip", { name: hide })).toBeInTheDocument();
    fireEvent.click(collapse);
    expect(screen.getByRole("link", { name: plugins })).toBeVisible();
    const expand = screen.getByRole("button", { name: show });
    fireEvent.focus(expand);
    expect(await screen.findByRole("tooltip", { name: show })).toBeInTheDocument();
  } finally {
    view.unmount();
    await appI18n.changeLanguage("en");
  }
});

it.each([["sidebar", false], ["rail", true]])("asks Home for the caret from the %s logo, but not when it opens in a new tab", (_name, sidebarHidden) => {
  viewport.desktop = true;
  useAssistantLayoutStore.setState({ sidebarHidden });
  function Request() { return <output>{useHomeRequest() ?? "none"}</output>; }
  render(<TooltipProvider><AssistantShell title="Learn" sidebar={null}><Request /></AssistantShell></TooltipProvider>);
  const logo = screen.getByRole("link", { name: "Assistant home" });
  for (const key of ["metaKey", "ctrlKey", "shiftKey", "altKey"]) {
    fireEvent.click(logo, { [key]: true });
    expect(screen.getByRole("status")).toHaveTextContent("none");
  }
  fireEvent.click(logo);
  expect(screen.getByRole("status")).toHaveTextContent("focus");
  act(answerHomeRequest);
});

it.each(["sidebar", "mobile", "drawer"])("keeps the %s header actions in one non-wrapping cluster at narrow widths", (variant) => {
  viewport.desktop = variant === "sidebar";
  const prior = useThemeStore.getState().sidebarWidths;
  useThemeStore.setState({ sidebarWidths: { ...prior, assistant: 160 } });
  try {
    const view = render(<AssistantShell title="Chat" sidebar={null} headerActions={<button aria-label="Extra action" />}><p>Transcript</p></AssistantShell>);
    if (variant === "drawer") fireEvent.click(screen.getByRole("button", { name: "Open chats" }));
    const header = variant === "mobile"
      ? view.container.querySelector("header")!
      : [...view.container.querySelectorAll("aside[data-tour=sidebar]")].at(-1)!.firstElementChild!;
    const actions = header.querySelector("[data-header-actions]")!;
    expect(actions).not.toBeNull();
    expect(actions).toHaveClass("flex-nowrap", "shrink-0", "-ml-1.5");
    expect(header).toHaveClass("flex-wrap", "justify-between");
    expect(actions).not.toHaveClass("ml-auto");
    // justify-between places the cluster at the end of a shared flex line;
    // on a wrapped line the negative margin aligns the first glyph with the brand.
    expect(actions).not.toHaveClass("justify-end", "self-end");
    for (const button of header.querySelectorAll("button")) expect(actions).toContainElement(button);
    expect(within(actions as HTMLElement).getByRole("button", { name: "Notifications" })).toBeInTheDocument();
    expect(within(actions as HTMLElement).getByRole("button", { name: "Search" })).toBeInTheDocument();
    expect(actions.parentElement).toBe(header);
  } finally {
    useThemeStore.setState({ sidebarWidths: prior });
  }
});

function setOwner() {
  useAuthStore.getState().setUser({
    id: "owner",
    email: "owner@example.com",
    display_name: "Owner",
    avatar_url: null,
    is_active: true,
    is_admin: false,
    mfa_enabled: true,
    email_verified: true,
    created_at: "2026-01-01T00:00:00Z",
  });
}

it.each([true, false])(
  "docks an unconfirmed CMA submission outside the transcript (desktop: %s)",
  (desktop) => {
    viewport.desktop = desktop;
    setOwner();
    const view = render(
      <TooltipProvider>
        <AssistantShell title="Chat" sidebar={null} cmaOperations={[receipt]}>
          <section aria-label="Transcript">Assistant reply</section>
        </AssistantShell>
      </TooltipProvider>,
    );
    const card = screen.getByRole("region", {
      name: "CMA submission: CMA setup",
    });
    expect(card).toBeVisible();
    expect(within(card).getByRole("status")).toHaveTextContent(
      "Submission unconfirmed",
    );
    expect(
      within(screen.getByRole("region", { name: "Transcript" })).queryByRole(
        "region",
        { name: "CMA submission: CMA setup" },
      ),
    ).not.toBeInTheDocument();
    expect(card.closest('[aria-label="Preview"]') !== null).toBe(desktop);
    view.rerender(
      <TooltipProvider>
        <AssistantShell title="Another chat" sidebar={null}>
          <section aria-label="Transcript">Another reply</section>
        </AssistantShell>
      </TooltipProvider>,
    );
    expect(
      screen.queryByRole("region", { name: "CMA submission: CMA setup" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("complementary", { name: "Preview" }),
    ).not.toBeInTheDocument();
  },
);

it.each([
  [cmaSession.connection.id, null, false],
  [cmaSession.connection.id, "completed", false],
  [cmaSession.connection.id, "submission_uncertain", true],
  ["another-connection", null, true],
  [undefined, null, true],
] as const)(
  "consolidates only a verified matching live session (connection: %s, reason: %s)",
  (serviceId, reason, showReceipt) => {
    viewport.desktop = true;
    setOwner();
    render(
      <TooltipProvider>
        <CmaSessionContext
          value={[
            {
              session: cmaSession,
              state: initialCmaSession(cmaSession),
              reconnect: () => undefined,
            },
          ]}
        >
          <AssistantShell
            title="Chat"
            sidebar={null}
            cmaOperations={[
              {
                ...receipt,
                service_id: serviceId,
                agent_id: cmaSession.agentId,
                reason,
                state: "waiting",
              },
            ]}
          >
            <section aria-label="Transcript">Assistant reply</section>
          </AssistantShell>
        </CmaSessionContext>
      </TooltipProvider>,
    );
    const preview = screen.getByRole("complementary", { name: "Preview" });
    expect(
      within(preview).getByRole("region", {
        name: `CMA session: ${cmaSession.title}`,
      }),
    ).toBeVisible();
    expect(
      within(preview).queryByRole("region", {
        name: "CMA submission: CMA setup",
      }) !== null,
    ).toBe(showReceipt);
  },
);

it("keeps execution access and elapsed request notices when a live card replaces its receipt", () => {
  viewport.desktop = true;
  setOwner();
  const operation: CmaOperation = {
    ...receipt,
    kind: "cma_response",
    agent_id: cmaSession.agentId,
    agent_ref_id: "0dc85e4c-6aaf-47de-9df0-e07a69b8ee19",
    response_id: "rsp-linked",
    operation_id: "rsp-linked",
    reason: null,
    status: "in_progress",
    state: "waiting",
    created_at: new Date(Date.now() - 11 * 60_000).toISOString(),
  };
  render(
    <TooltipProvider>
      <CmaSessionContext value={[{
        session: cmaSession,
        state: initialCmaSession(cmaSession),
        reconnect: () => undefined,
      }]}>
        <AssistantShell title="Chat" sidebar={null} cmaOperations={[operation]}>
          <section aria-label="Transcript">Assistant reply</section>
        </AssistantShell>
      </CmaSessionContext>
    </TooltipProvider>,
  );
  const card = screen.getByRole("region", { name: `CMA session: ${cmaSession.title}` });
  expect(within(card).getByRole("button", { name: "View execution" })).toBeVisible();
  expect(within(card).getByText(/CMA still reports it as running/)).not.toBeVisible();
  fireEvent.click(within(card).getByRole("button", { name: "Submission details" }));
  expect(within(card).getByText(/CMA still reports it as running/)).toBeVisible();
  expect(within(card).getByRole("button", { name: "Pin CMA session" })).toBeVisible();
  expect(within(card).getByText("Recent actions")).toBeVisible();
  expect(screen.queryByRole("region", { name: "CMA submission: CMA task" })).not.toBeInTheDocument();
});

it("uses the authorized live Agent detail for the source receipt's initial task", () => {
  setOwner();
  const operation: CmaOperation = {
    ...receipt,
    agent_id: cmaSession.agentId,
    operation_id: "original-lifecycle",
    status: "succeeded",
    state: "delivered",
    reason: "completed",
  };
  render(
    <TooltipProvider>
      <CmaSessionContext value={[{
        session: {
          ...cmaSession,
          initialTask: { status: "working", first_message: { purpose: "task", state: "completed" } },
          origin: {
            service_id: cmaSession.connection.id,
            agent_id: cmaSession.agentId,
            conversation_id: "source",
            turn_id: operation.turn_id,
            specialist_id: "agent",
            cma_url: null,
          },
        },
        state: initialCmaSession(cmaSession),
        reconnect: () => undefined,
      }]}>
        <AssistantShell title="Chat" sidebar={null} cmaOperations={[operation]} cmaConversationId="source">
          <section aria-label="Transcript">Assistant reply</section>
        </AssistantShell>
      </CmaSessionContext>
    </TooltipProvider>,
  );
  const card = screen.getByRole("region", { name: `CMA session: ${cmaSession.title}` });
  fireEvent.click(within(card).getByRole("button", { name: "Submission details" }));
  const requests = within(card).getByRole("region", { name: "CMA requests" });
  expect(within(requests).getByRole("status")).toHaveTextContent("Completed");
});

function renderCmaOperations(operations: readonly CmaOperation[]) {
  setOwner();
  return render(
    <TooltipProvider>
      <CmaSessionContext value={[{
        session: cmaSession,
        state: { ...initialCmaSession(cmaSession), status: "ready" },
        reconnect: () => undefined,
      }]}>
        <AssistantShell title="Chat" sidebar={null} cmaOperations={operations}>
          <section aria-label="Transcript">Assistant reply</section>
        </AssistantShell>
      </CmaSessionContext>
    </TooltipProvider>,
  );
}

const linkedRequest: CmaOperation = {
  ...receipt,
  kind: "cma_response",
  agent_id: cmaSession.agentId,
  agent_ref_id: "0dc85e4c-6aaf-47de-9df0-e07a69b8ee19",
  response_id: "rsp-linked",
  operation_id: "rsp-linked",
  reason: null,
  state: "waiting",
  status: "queued",
};

it.each([
  [{ status: "queued" }, "Queued"],
  [{ status: "waiting_approval" }, "Needs approval"],
  [{ status: "connection_required" }, "Needs connection"],
  [{ status: "paused" }, "Paused"],
  [{ state: "submitting", status: null }, "Submitting"],
  [{ status: null }, "Awaiting status"],
  [{ state: "cancelling" }, "Stopping tracking"],
  [{ state: "delivered", status: "completed", reason: "completed" }, "Completed"],
] as const)("retains request status %s alongside the live agent status", (patch, label) => {
  viewport.desktop = true;
  renderCmaOperations([{ ...linkedRequest, ...patch }]);
  const details = screen.getByRole("button", { name: "Submission details" });
  expect(details).toHaveAttribute("aria-expanded", "false");
  expect(screen.queryByRole("region", { name: "CMA requests" })).not.toBeInTheDocument();
  expect(screen.getByText("rsp-linked")).not.toBeVisible();
  fireEvent.click(details);
  const requests = screen.getByRole("region", { name: "CMA requests" });
  expect(within(requests).getByRole("status")).toHaveTextContent(label);
  expect(requests.querySelector(".animate-spin")).toBeNull();
  expect(within(requests).getByText("rsp-linked")).toBeVisible();
  expect(within(requests).getByText("request")).toBeVisible();
  expect(within(requests).queryByRole("button", { name: "Submission details" })).not.toBeInTheDocument();
  fireEvent.click(details);
  expect(requests).not.toBeVisible();
});

it("offers one execution panel for the newest active request and bounds older request rows", () => {
  viewport.desktop = true;
  const operations = Array.from({ length: 7 }, (_, index) => ({
    ...linkedRequest,
    id: `request-${index}`,
    response_id: `rsp-${index}`,
    operation_id: `rsp-${index}`,
    created_at: new Date(Date.UTC(2026, 10, 10, index)).toISOString(),
    state: index === 3 || index === 4 ? "waiting" : "delivered",
    status: index === 3 || index === 4 ? "queued" : "completed",
    reason: index === 3 || index === 4 ? null : "completed",
  }));
  renderCmaOperations(operations);
  expect(screen.getAllByRole("button", { name: "Submission details" })).toHaveLength(1);
  fireEvent.click(screen.getByRole("button", { name: "Submission details" }));
  const requests = screen.getByRole("region", { name: "CMA requests" });
  const controls = screen.getByRole("group", { name: "CMA session controls" });
  const execution = within(controls).getAllByRole("button", { name: "View execution" });
  expect(execution).toHaveLength(1);
  expect(execution[0]).toHaveAttribute("data-agent-id", linkedRequest.agent_ref_id);
  expect(execution[0]).toHaveAttribute("data-response-id", "rsp-4");
  expect(requests.querySelectorAll("[data-cma-request]")).toHaveLength(3);
  expect(requests.querySelector("[data-cma-request]")).toHaveAttribute("data-cma-request", "request-4");
  fireEvent.click(within(requests).getByRole("button", { name: "Show older requests (4)" }));
  expect(requests.querySelectorAll("[data-cma-request]")).toHaveLength(6);
  expect(within(controls).getAllByRole("button", { name: "View execution" })).toHaveLength(1);
  expect(within(requests).queryByRole("button", { name: "View execution" })).not.toBeInTheDocument();
  expect(screen.getAllByRole("button", { name: "Submission details" })).toHaveLength(1);
});

it.each([true, false])("keeps live work ahead of a bounded submission history (desktop: %s)", (desktop) => {
  viewport.desktop = desktop;
  renderCmaOperations(Array.from({ length: 20 }, (_, index) => ({ ...receipt, id: `older-${index}` })));
  const stack = screen.getByRole("complementary", { name: "CMA sessions" });
  expect(stack.firstElementChild).toHaveAttribute("aria-label", `CMA session: ${cmaSession.title}`);
  expect(stack.querySelectorAll("[data-cma-operation]")).toHaveLength(3);
  fireEvent.click(within(stack).getByRole("button", { name: "Show older CMA submissions (17)" }));
  expect(stack.querySelectorAll("[data-cma-operation]")).toHaveLength(6);
});

it.each([true, false])("has one title and Rename for legacy, workspace, loading and resolved threads (desktop: %s)", (desktop) => {
  viewport.desktop = desktop;
  const rename = vi.fn().mockResolvedValue(undefined);
  const view = render(<AssistantShell title="Legacy chat" sidebar={null} onRenameTitle={rename}><p>Transcript</p></AssistantShell>);
  expect(screen.getAllByText("Legacy chat")).toHaveLength(1);
  expect(screen.getAllByRole("button", { name: "Rename chat" })).toHaveLength(1);
  fireEvent.click(screen.getByRole("button", { name: "Rename chat" }));
  expect(screen.getByRole("textbox", { name: "Chat title" })).toHaveValue("Legacy chat");
  fireEvent.click(screen.getByRole("button", { name: "Cancel rename" }));
  view.rerender(<AssistantShell title="Automations" sidebar={null}><p>Workspace</p></AssistantShell>);
  expect(screen.getAllByRole("heading", { name: "Automations" })).toHaveLength(1);
  expect(screen.queryByRole("button", { name: "Rename chat" })).not.toBeInTheDocument();
  view.rerender(<AssistantShell title="Loading thread" sidebar={null} onRenameTitle={rename}><p>Loading agent</p></AssistantShell>);
  expect(screen.getAllByText("Loading thread")).toHaveLength(1);
  expect(screen.getAllByRole("button", { name: "Rename chat" })).toHaveLength(1);
  view.rerender(<AssistantShell title="Resolved thread" contentTitle={desktop} sidebar={null} onRenameTitle={rename}>
    <ThreadHeader name="NyxBot" kind="nyxbot" destroyed={false} title={desktop ? "Resolved thread" : undefined} onRenameTitle={rename} />
  </AssistantShell>);
  expect(screen.getAllByText("Resolved thread")).toHaveLength(1);
  expect(screen.getAllByRole("button", { name: "Rename chat" })).toHaveLength(1);
});

it.each([true, false])("mounts mock scenarios once at every width (desktop: %s)", (desktop) => {
  viewport.desktop = desktop;
  render(<QueryClientProvider client={new QueryClient()}><TooltipProvider>
    <AssistantShell title="Chat" sidebar={null} headerActions={<MockScenariosAction />}><p>Transcript</p></AssistantShell>
  </TooltipProvider></QueryClientProvider>);
  expect(screen.getAllByRole("button", { name: "Mock scenarios" })).toHaveLength(1);
});
