import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it } from "vitest";
import { accountKey } from "@/hooks/use-assistant-workspaces";
import { changes, workspaceRefresh } from "@/hooks/workspace-refresh";
import { appI18n } from "@/i18n";
import { getAssistantIdentityRevision, transitionAssistantIdentity } from "@/lib/assistant/identity";
import { useAuthStore } from "@/stores/auth-store";
import { CmaDecision } from "./workspace-setup/cma-decision";
import { WorkspaceCmaAgents } from "./workspace-cma-agents";

const client = new QueryClient();
const workspace = "wsp_00000000000000000000000000";
const now = "2026-12-01T08:00:00Z";
const initial = {
  name: "<b>Writer</b>", agent: "agt_one", review: "a".repeat(64), preset: "guarded",
  share: null, grant: null, registration: null, renewable: false,
};
const grant = { state: "active", access: "owner", expires_at: "2026-12-31T08:00:00Z",
  daily_limit: 5, total_limit: 20, used_today: 1, used_total: 3, resets_at: "2026-12-02T00:00:00Z", end: null };
const registration = { name: "CMA Agent 111111", state: "active", enabled: true, may_start: { allowed: true, obstacles: [] } };
const linked = { ...initial, share: { state: "active" }, grant, registration };
let items: unknown[];
let writes: unknown[];
let unavailable: boolean;
let connection: string | null;
let failure: string | undefined;
let next: string | null;

function show(enabled = true, stopped = false) {
  useAuthStore.setState({ user: { id: "owner", capabilities: { enabled_features: [
    "assistant:workspaces", ...(enabled ? ["assistant:workspace-cma-agents"] : []),
  ] } } as never });
  render(<QueryClientProvider client={client}>
    <WorkspaceCmaAgents board={{ user: "owner", revision: getAssistantIdentityRevision(), workspace }} name="Studio" stopped={stopped} />
  </QueryClientProvider>);
  return userEvent.setup();
}

beforeEach(() => {
  transitionAssistantIdentity("owner");
  items = [initial];
  writes = [];
  unavailable = false;
  connection = null;
  failure = undefined;
  next = null;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    const base = "/assistant/nyxagent/workspaces/cma-agents";
    if (init.method === "POST") {
      expect(endpoint).toBe(base);
      const body = JSON.parse(String(init.body));
      writes.push(body);
      if (failure) return Response.json({ error: failure }, { status: 503 });
      if (body.action === "connect") {
        connection = null;
        return Response.json({ ok: true });
      }
      items = [linked];
      return Response.json(linked);
    }
    expect(endpoint).toBe(base + "?workspace=" + workspace);
    if (unavailable) return Response.json({ error: "cma_not_available" }, { status: 503 });
    return Response.json({ items, now, next_cursor: next, connection });
  };
});

afterEach(async () => {
  cleanup();
  client.clear();
  globalThis.__nyxidAssistantHttpMock = undefined;
  useAuthStore.setState({ user: null });
  await appI18n.changeLanguage("en");
});

it.each([
  ["en", "CMA agent", "Link agent", "Guarded", "Earlier chats", "final answers", "Only you"],
  ["zh-CN", "CMA 智能体", "关联智能体", "受保护", "此前与此智能体", "最终答复", "只有你"],
  ["zh-TW", "CMA 代理程式", "連結代理程式", "受保護", "先前與此代理程式", "最終答覆", "只有你"],
])("requires deliberate consent and shows the two notices in %s", async (language, title, link, rules, chats, answers, owner) => {
  await appI18n.changeLanguage(language);
  const u = show();
  await u.click(screen.getByRole("button", { name: title }));
  expect(await screen.findByText("<b>Writer</b>")).toBeVisible();
  await u.click(await screen.findByRole("button", { name: link }));
  expect(screen.getByText("Studio")).toBeVisible();
  for (const part of [rules, chats, answers, owner]) expect(screen.getByText(new RegExp(part))).toBeVisible();
  expect(screen.getByRole("button", { name: link })).toBeDisabled();
  expect(screen.getByRole("combobox")).toHaveValue("30");
  await u.selectOptions(screen.getByRole("combobox"), "7");
  await u.click(screen.getByRole("checkbox"));
  await u.click(screen.getByRole("button", { name: link }));
  await waitFor(() => expect(writes).toEqual([{ action: "link", workspace, agent: "agt_one", preset: "guarded",
    review: initial.review, expires_at: "2026-12-08T08:00:00.000Z" }]));
});

it("refreshes today's starts in the open CMA list when work moves", async () => {
  items = [linked];
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  await screen.findByText("1 of 5 starts used today");
  items = [{ ...linked, grant: { ...grant, used_today: 2 } }];
  const account = accountKey({ user: "owner", revision: getAssistantIdentityRevision() });
  const refresh = workspaceRefresh(client, account, workspace, () => false);
  refresh.request(changes(JSON.stringify([{
    kind: "work_item.moved", item: "wrk_00000000000000000000000000", from: "queued", status: "working",
  }])));
  expect(await screen.findByText("2 of 5 starts used today")).toBeVisible();
  expect(writes).toEqual([]);
});

it("reports availability and usage separately and never interrupts an active grant to renew", async () => {
  items = [linked];
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  expect(await screen.findByText(/May start work until/)).toBeVisible();
  expect(screen.getByText("1 of 5 starts used today")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Renew" })).toBeNull();
  expect(screen.getByText(/Stopping interrupts/)).toBeVisible();
  expect(writes).toHaveLength(0);
});

it("distinguishes an unconfirmed registration from a paused one and shows both names", async () => {
  items = [
    { ...linked, registration: null },
    { ...linked, agent: "second", name: "Editor", registration: { ...registration, enabled: false, state: "paused" } },
  ];
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  expect(await screen.findByText("Linked, waiting for CMA")).toBeVisible();
  expect(screen.getByText("Linked but can’t take work yet")).toBeVisible();
  expect(screen.getByText("Editor")).toBeVisible();
  expect(screen.getByText("CMA Agent 111111")).toBeVisible();
  expect(screen.queryByText(/May start work until/)).toBeNull();
});

it("shows the current status, including a stopped link and every end reason", async () => {
  items = [
    { ...linked, grant: { ...grant, daily_limit: null } },
    { ...linked, agent: "a2", registration: { ...registration, may_start: { allowed: false, obstacles: ["workspace"] } } },
    ...["revoked", "expired", "share_changed", "exhausted", "revoked"].map((reason, i) => ({
      ...linked, agent: "b" + i, grant: { ...grant, state: "ended", end: { phase: i === 4 ? "stopping" : "done", reason } },
    })),
  ];
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  expect(await screen.findByText("Being stopped")).toBeVisible();
  expect(screen.getByText("Linked but can’t take work yet")).toBeVisible();
  expect(screen.getByText(/doesn’t allow/)).toBeVisible();
  expect(screen.getAllByText(/Ended ·/)).toHaveLength(4);
  expect(screen.queryByText(/May start/)).toBeNull();
});

it("allows only proven actions for unknown CMA values without hiding other agents", async () => {
  const future = [
    { ...linked, share: { state: "future" } },
    { ...linked, grant: { ...grant, state: "future" } },
    { ...linked, grant: { ...grant, access: "future" } },
    { ...linked, grant: { ...grant, state: "ended", end: { phase: "future", reason: "expired" } } },
    { ...linked, grant: { ...grant, state: "ended", end: { phase: "done", reason: "future" } } },
    { ...initial, share: { state: "future" } },
    { ...linked, grant: { ...grant, state: "ended", access: "future", end: { phase: "done", reason: "future" } } },
  ];
  items = [...future.map((item, i) => ({ ...item, name: "Future " + i, agent: "unknown" + i, renewable: true })), linked];
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  expect(await screen.findByText(/May start work until/)).toBeVisible();
  const row = (i: number) => within(screen.getByText("Future " + i).closest("section")!);
  for (const i of [0, 1, 2, 3, 4, 5, 6]) {
    expect(row(i).getByText(i === 4 ? "Ended" : "Unavailable")).toBeVisible();
    expect(!!row(i).queryByText("Renew")).toBe(i === 4);
    expect(!!row(i).queryByText("Stop taking work")).toBe(i === 0 || i === 2);
    expect(!!row(i).queryByText("Unlink")).toBe(i !== 0 && i !== 5);
  }
  expect(screen.queryByText("Link agent")).toBeNull();
  await u.click(row(4).getByText("Renew"));
  await u.click(screen.getByRole("checkbox"));
  await u.click(screen.getByText("Renew"));
  await waitFor(() => expect(writes[0]).toMatchObject({ action: "renew", agent: "unknown4" }));
});

it.each(["stop", "unlink"])("allows %s on the page when CMA access is unknown", async action => {
  items = [{ ...linked, grant: { ...grant, access: "new_scope" } }];
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  expect(await screen.findByText("Unavailable")).toBeVisible();
  const text = action === "stop" ? "Stop taking work" : "Unlink";
  await u.click(screen.getByText(text));
  await u.click(screen.getByText(text));
  await waitFor(() => expect(writes[0]).toEqual({ action, workspace, agent: initial.agent, review: initial.review }));
});

it.each([
  ["en", "CMA agent", "This agent is no longer in the workspace. Share it again to continue."],
  ["zh-CN", "CMA 智能体", "此智能体已不在工作区中。请重新共享以继续。"],
  ["zh-TW", "CMA 代理程式", "此代理程式已不在工作區中。請重新分享以繼續。"],
])("explains how to share a removed agent again in %s", async (locale, title, message) => {
  await appI18n.changeLanguage(locale);
  items = [{ ...linked, renewable: true, share: { state: "cancelled" },
    grant: { ...grant, state: "ended", end: { phase: "done", reason: "removed_from_workspace" } } }];
  const u = show();
  await u.click(screen.getByText(title!));
  expect(await screen.findByText(message!)).toBeVisible();
});

it("offers Link agent after cancellation and restores with the prior grant", async () => {
  items = [{ ...linked, renewable: true, share: { state: "cancelled" },
    grant: { ...grant, state: "ended", end: { phase: "done", reason: "share_changed" } } }];
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  expect(await screen.findByText("Not linked")).toBeVisible();
  expect(screen.queryByText("Renew")).toBeNull();
  await u.click(screen.getByRole("button", { name: "Link agent" }));
  await u.click(screen.getByRole("checkbox"));
  await u.click(screen.getByRole("button", { name: "Link agent" }));
  await waitFor(() => expect(writes[0]).toMatchObject({ action: "renew", agent: initial.agent }));
});

it("does not offer actions for a replaced, closed or stopping agent", async () => {
  items = [
    { ...initial, replaced: true },
    { ...initial, agent: "closed", share: { state: "closed" } },
    { ...linked, agent: "stopping", renewable: false, share: { state: "cancelled" },
      grant: { ...grant, state: "ended", end: { phase: "stopping", reason: "share_changed" } } },
  ];
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  expect(await screen.findByText("Replaced by another agent in this workspace.")).toBeVisible();
  expect(screen.getByText(/Choose another agent/)).toBeVisible();
  expect(screen.getByText("Being stopped")).toBeVisible();
  expect(screen.queryByRole("button", { name: /Link agent|Renew|Unlink|Stop taking work/ })).toBeNull();
});

it("offers only withdrawal for a linked agent that was deleted in CMA", async () => {
  items = [
    { ...linked, deleted: true },
    { ...linked, agent: "ungranted", deleted: true, grant: null, registration: null },
  ];
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  expect(await screen.findAllByText(/This agent was deleted in CMA/)).toHaveLength(2);
  expect(screen.queryByText(/You can renew/)).toBeNull();
  expect(screen.queryByRole("button", { name: /Link agent|Renew/ })).toBeNull();
  expect(screen.getByRole("button", { name: "Stop taking work" })).toBeVisible();
  expect(screen.getAllByRole("button", { name: "Unlink" })).toHaveLength(2);
});

it("does not call an empty page the end while more agents remain", async () => {
  items = [];
  next = "more";
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  expect(await screen.findByRole("button", { name: "Load more" })).toBeVisible();
  expect(screen.queryByText("No CMA agents found.")).toBeNull();
});

it("keeps stop and unlink available when the workspace is stopped", async () => {
  items = [linked];
  const u = show(true, true);
  await u.click(screen.getByText("CMA agent"));
  await u.click(await screen.findByText("Stop taking work"));
  await u.click(screen.getByText("Back"));
  expect(screen.queryByText("Renew")).toBeNull();
  await u.click(screen.getByText("Unlink"));
  expect(screen.getByText(/The agent stays in CMA/)).toBeVisible();
  await u.click(screen.getByText("Unlink"));
  await waitFor(() => expect(writes).toEqual([{ workspace, agent: "agt_one", review: initial.review, action: "unlink" }]));
});

it("explains an unavailable deployment and offers no link action", async () => {
  unavailable = true;
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  expect(await screen.findByText("Linking CMA agents isn’t available yet.")).toBeVisible();
  expect(screen.queryByText("Link agent")).toBeNull();
});

it.each([
  ["en", "CMA agent", "An administrator has to connect CMA to this workspace first.", "Link agent"],
  ["zh-CN", "CMA 智能体", "管理员必须先将 CMA 连接到此工作区。", "关联智能体"],
  ["zh-TW", "CMA 代理程式", "管理員必須先將 CMA 連線至此工作區。", "連結代理程式"],
])("shows the administrator requirement before choosing an agent in %s", async (locale, title, message, link) => {
  connection = "connection_admin";
  await appI18n.changeLanguage(locale);
  const u = show();
  await u.click(screen.getByText(title));
  expect(await screen.findByText(message)).toBeVisible();
  expect(screen.queryByText(link)).toBeNull();
  expect(writes).toEqual([]);
});

it("keeps withdrawal available while the connection is disabled", async () => {
  connection = "connection_disabled";
  items = [initial, { ...linked, agent: "previous", registration: null }];
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  expect(await screen.findByText("The CMA connection to this workspace is disabled.")).toBeVisible();
  expect(screen.queryByText(/Connect CMA|Link agent|Renew/)).toBeNull();
  expect(screen.getByText("Stop taking work")).toBeVisible();
  expect(screen.getByText("Unlink")).toBeVisible();
});

it("connects for an earlier link without changing permission", async () => {
  connection = "connect";
  items = [{ ...linked, registration: null }];
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  const connect = await screen.findByRole("button", { name: "Connect CMA" });
  expect(writes).toEqual([]);
  await u.click(connect);
  await waitFor(() => expect(screen.queryByText("Connect CMA")).toBeNull());
  expect(await screen.findByText("Linked, waiting for CMA")).toBeVisible();
  expect(writes).toEqual([{ workspace, action: "connect" }]);
});

it("explains a connection refusal at confirmation", async () => {
  failure = "connection_failed";
  const u = show();
  await u.click(screen.getByText("CMA agent"));
  await u.click(await screen.findByText("Link agent"));
  await u.click(screen.getByRole("checkbox"));
  await u.click(screen.getByText("Link agent"));
  expect(await screen.findByText("Couldn’t connect CMA to this workspace. Refresh and try again.")).toBeVisible();
});

it("keeps the choice hidden when disabled", () => {
  show(false);
  expect(screen.queryByText("CMA agent")).toBeNull();
});

function decision(action: string, button: boolean, future = false) {
  useAuthStore.setState({ user: { id: "owner" } as never });
  const view = { ...initial, conversation: "private", agent_name: initial.name, workspace_name: "Studio",
    action, workspace, button, unavailable: future, can_confirm: true, expires_at: grant.expires_at, active_until: null };
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    expect(endpoint).toBe("/assistant/nyxagent/workspaces/cma-agents/request");
    if (init.method === "POST") {
      writes.push(JSON.parse(String(init.body)));
      if (future) return Response.json(action === "unlink"
        ? { share: { state: "cancelled" }, grant: { ...grant, state: "future" } }
        : { ...linked, grant: { ...grant, access: "future", state: "ended", end: { reason: "revoked", phase: "stopping" } } });
      return Response.json(action === "unlink" ? { share: { state: "cancelled" }, grant: null } : linked);
    }
    if (connection && connection !== "connect") return Response.json({ error: connection }, { status: 403 });
    return Response.json({ ...view, connects: connection === "connect" });
  };
  render(<QueryClientProvider client={client}>
    <CmaDecision id="request" conversation={button ? "private" : undefined} deny={button ? undefined : async () => writes.push("denied")} />
  </QueryClientProvider>);
  return userEvent.setup();
}

it.each([
  ["en", "Link agent", "Earlier chats", "final answers"],
  ["zh-CN", "关联智能体", "此前与此智能体", "最终答复"],
  ["zh-TW", "連結代理程式", "先前與此代理程式", "最終答覆"],
])("shows consent before a signed-in CMA chat decision in %s", async (language, link, chats, answers) => {
  await appI18n.changeLanguage(language);
  const u = decision("link", false);
  const confirm = await screen.findByRole("button", { name: link });
  expect(confirm).toBeDisabled();
  expect(screen.getByText(new RegExp(chats))).toBeVisible();
  expect(screen.getByText(new RegExp(answers))).toBeVisible();
  expect(writes).toEqual([]);
  await u.click(screen.getByRole("checkbox"));
  await u.click(confirm);
  await waitFor(() => expect(writes).toEqual([{ review: initial.review }]));
});

it("shows the administrator requirement before a chat decision", async () => {
  connection = "connection_admin";
  const u = decision("link", false);
  expect(await screen.findByText("An administrator has to connect CMA to this workspace first.")).toBeVisible();
  expect(screen.queryByText("Link agent")).toBeNull();
  expect(screen.getByText("Deny")).toBeVisible();
  connection = null;
  await u.click(screen.getByText("Refresh"));
  expect(await screen.findByText("Link agent")).toBeDisabled();
  expect(writes).toEqual([]);
});

it("tells an administrator that confirming in chat connects CMA", async () => {
  connection = "connect";
  decision("link", false);
  expect(await screen.findByText("Confirming also connects CMA to this workspace.")).toBeVisible();
  expect(screen.getByText("Link agent")).toBeDisabled();
  expect(writes).toEqual([]);
});

it.each([true, false])("withdraws an unavailable grant in chat (direct button %s)", async button => {
  const u = decision(button ? "unlink" : "stop", button, true);
  expect(await screen.findByText("Unavailable")).toBeVisible();
  await u.click(screen.getByRole("button", { name: button ? "Unlink" : "Stop taking work" }));
  expect(await screen.findByText(button ? "Not linked" : "Being stopped")).toBeVisible();
  expect(writes).toEqual([{ review: initial.review }]);
});

it("shows one direct named button and waits for the unlink response", async () => {
  const u = decision("unlink", true);
  const button = await screen.findByRole("button", { name: "Unlink" });
  expect(screen.getAllByRole("button")).toHaveLength(1);
  expect(screen.getByText("<b>Writer</b>")).toBeVisible();
  expect(screen.getByText("Studio")).toBeVisible();
  expect(writes).toEqual([]);
  await u.click(button);
  expect(await screen.findByText("Not linked")).toBeVisible();
  expect(writes).toEqual([{ review: initial.review }]);
});

it("keeps the normal denial on the Ask every time stop card", async () => {
  const u = decision("stop", false);
  expect(await screen.findByRole("button", { name: "Stop taking work" })).toBeVisible();
  await u.click(screen.getByRole("button", { name: "Deny" }));
  expect(writes).toEqual(["denied"]);
});
