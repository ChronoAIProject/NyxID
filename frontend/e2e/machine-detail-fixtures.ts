import { test, type Page, type Route } from "@playwright/test";
import { billingWallet, billingReadiness } from "../src/test/billing-fixture";
import type { z } from "zod";
import type { assistantAgentListSchema } from "../src/schemas/assistant-nyxagent";

export const machineId = "11111111-1111-4111-8111-111111111111";
export const otherMachineId = "22222222-2222-4222-8222-222222222222";
const createdAt = "2026-10-14T01:00:00Z";
export const emptyCapabilities = {
  shell: false,
  files: false,
  browser: false,
  computer: false,
  developer_browser: false,
};
export const agent = {
  id: "agent-research",
  name: "Researcher",
  display_name: "Fixture researcher",
  owner_id: "test-user",
  owner_kind: "person",
  kind: "specialist",
  created_by: "user",
  status: "idle",
  can_maintain: true,
  services: ["preserved-service"],
  account_read: true,
  machines: [otherMachineId],
  logins: ["agent-login-preserve"],
  guest_access: { "preserved-service": "read" },
  created_at: createdAt,
  last_active_at: createdAt,
} satisfies z.input<typeof assistantAgentListSchema>["agents"][number];

export interface ApiWrite {
  path: string;
  method: string;
  body: unknown;
  key?: string;
}
export interface MachineMock {
  machineName: string;
  assigned: boolean;
  writes: ApiWrite[];
  reads: string[];
  unknown: string[];
  agents: boolean;
  capabilitiesEditable: boolean;
}

export async function fixtureError(
  route: Route,
  status: number,
  message: string,
) {
  await route.fulfill({
    status,
    json: { error: "fixture_error", error_code: status, message },
  });
}

/** One fail-closed router: unknown API paths are fulfilled locally, never continued. */
export async function installMachineMock(
  page: Page,
  options: Partial<MachineMock> = {},
) {
  const baseURL = test.info().project.use.baseURL;
  if (!baseURL) throw new Error("Machine fixtures require an explicit browser baseURL");
  const appOrigin = new URL(baseURL).origin;
  // Keep unrelated Assistant fixtures while exercising the real access clients.
  await page.addInitScript(() => {
    type Handler = (request: { endpoint: string; init: RequestInit }) => Response | Promise<Response | undefined> | undefined;
    let handler: Handler | undefined;
    Object.defineProperty(globalThis, "__nyxidAssistantHttpMock", {
      configurable: true,
      get: () => (request: Parameters<Handler>[0]) =>
        /^\/assistant\/nyxagent\/agents(?:\/|\?|$)/.test(request.endpoint) ||
        /^\/assistant\/nyxagent\/conversations\/[^/]+(?:\?[^#]*\bcard=|\/acknowledgements\/)/.test(request.endpoint)
          ? undefined
          : handler?.(request),
      set: (next: Handler) => { handler = next; },
    });
  });
  const state: MachineMock = {
    machineName: "fixture-machine",
    assigned: false,
    writes: [],
    reads: [],
    unknown: [],
    agents: false,
    capabilitiesEditable: true,
    ...options,
  };
  const node = () => ({
    id: machineId,
    name: state.machineName,
    owner: { kind: "user", id: "test-user", display_name: "Fixture owner" },
    status: "online",
    is_connected: true,
    metadata: { provisioning_source: "manual", agent_version: "0.72.0", os: "linux", arch: "amd64", ip_address: null },
    machine_confirm: "changes",
    allow_single_user_saved_logins: false,
    machine: {
      version: 1,
      shell: true,
      files: true,
      browser: true,
      computer: true,
      computer_ready: true,
      computer_mode: "standard",
      cua_version: null,
      computer_tools: [],
      browser_isolated: true,
      commands_isolated: true,
      saved_login_ready: true,
      os: "linux",
      arch: "amd64",
      roots: ["/workspace"],
      authority_versions: [2],
    },
  });
  await page.routeWebSocket("**/*", (socket) => {
    // Keep intercepted connections local. Vite needs its connected handshake;
    // immediately closing its socket causes a development-client error loop.
    if (new URL(socket.url()).pathname === "/")
      socket.send(JSON.stringify({ type: "connected" }));
    socket.onMessage(() => {});
  });
  await page.route("**/*", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const local = url.origin === appOrigin;
    if (!local) return route.abort("blockedbyclient");
    const api = url.pathname.startsWith("/api/");
    if (!api) {
      // Only app assets/documents can leave this router. OAuth, MCP, arbitrary
      // fetches and other origins are denied, including localhost on other ports.
      if (
        local &&
        ["document", "script", "stylesheet", "image", "font", "other"].includes(
          request.resourceType(),
        ) &&
        request.method() === "GET" &&
        !/^\/(oauth|mcp|health|\.well-known)(\/|$)/.test(url.pathname)
      )
        return route.continue();
      return route.abort("blockedbyclient");
    }
    const path = url.pathname.replace(/^\/api\/v1/, "");
    const method = request.method();
    if (method === "GET") state.reads.push(path + url.search);
    else
      state.writes.push({
        path,
        method,
        body: request.postData() ? request.postDataJSON() : null,
        key: request.headers()["idempotency-key"],
      });
    let body: unknown;
    if (method !== "GET") {
      state.unknown.push(`${method} ${path}`);
      return fixtureError(
        route,
        404,
        "Unconfigured fixture mutation blocked locally",
      );
    }
    if (path === "/users/me")
      body = {
        id: "test-user",
        email: "fixture@example.test",
        display_name: "Fixture owner",
        is_admin: false,
        is_active: true,
        email_verified: true,
        onboarding_completed: true,
        created_at: createdAt,
        capabilities: {
          billing_available: true,
          enabled_features: [
            "experimental:ai-assistant",
            "assistant:machine-capabilities",
          ],
        },
      };
    else if (path === "/nodes")
      body = { nodes: [node()] };
    else if (path === `/nodes/${machineId}`) body = node();
    else if (path === "/machines/updates") body = [];
    else if (path === `/machines/${machineId}/activity`)
      body = { machine_name: state.machineName, entries: [], agents: [], next_cursor: null };
    else if (path === "/assistant/nyxagent/agents")
      body = {
        limits: {
          skip_destructive_confirmation: false,
          max_live_subagents: 2,
          max_concurrent_subagent_turns: 1,
          max_live_subagents_limit: 8,
          max_concurrent_subagent_turns_limit: 4,
        },
        agents: state.agents
          ? [
              {
                ...agent,
                machines: state.assigned
                  ? [otherMachineId, machineId]
                  : [otherMachineId],
              },
            ]
          : [],
      } satisfies z.input<typeof assistantAgentListSchema>;
    else if (path === `/assistant/nyxagent/agents/${agent.id}`)
      body = {
        agent: {
          ...agent,
          machines: state.assigned
            ? [otherMachineId, machineId]
            : [otherMachineId],
        },
        memory: [],
        threads: [],
      };
    else if (path === `/assistant/nyxagent/agents/${agent.id}/machines`)
      body = state.assigned
        ? [
            {
              node_id: machineId,
              name: state.machineName,
              revision: 8,
              protocol_v2: true,
              can_edit: state.capabilitiesEditable,
              legacy: false,
              mode: "shared_legacy",
              capabilities: emptyCapabilities,
              ceiling: {
                shell: true,
                files: true,
                browser: true,
                computer: true,
                developer_browser: true,
              },
              saved_login_ids: ["agent-login-preserve"],
            },
          ]
        : [];
    else if (path === "/billing/wallet/readiness")
      body = billingReadiness(billingWallet({
        owner_id: "test-user",
        available: "12",
        available_credits: 12,
      }));
    else if (path === "/public/config")
      body = { mcp_url: "https://fixture.example.test/mcp" };
    else if (path === "/orgs") body = { organizations: [], orgs: [] };
    else if (path === "/api-keys") body = { keys: [] };
    else {
      state.unknown.push(`${method} ${path}`);
      return fixtureError(
        route,
        404,
        "Fixture endpoint intentionally unavailable",
      );
    }
    return route.fulfill({ json: body });
  });
  return state;
}
