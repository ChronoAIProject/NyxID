// Docs site navigation manifest — the publish gate for the public /docs site.
//
// Every page here maps a route slug to a markdown file under `/docs/site/<slug>.md`
// (mirrored to `frontend/public/docs/<slug>.md` by the `docsSync()` Vite plugin and
// fetched at runtime). Files under `/docs` that are NOT referenced here stay private.
//
export type DocTabId = "nyxbot" | "ai" | "web" | "cli";

export interface DocPageRef {
  /** Route slug = path under /docs/site without `.md`, e.g. "ai/guides/mcp-proxy". */
  readonly slug: string;
  readonly title: string;
}

export interface DocGroup {
  readonly group: string;
  readonly pages: readonly DocPageRef[];
}

export interface DocTab {
  readonly id: DocTabId;
  readonly label: string;
  /** One-line blurb for the /docs landing card. */
  readonly blurb: string;
  readonly groups: readonly DocGroup[];
}

// Each first page is the entry point from the public docs landing page.
export const DOCS_TABS: readonly DocTab[] = [
  {
    id: "nyxbot",
    label: "NyxBot",
    blurb: "Ask a question in chat using one of your connected services.",
    groups: [
      {
        group: "Get Started",
        pages: [
          { slug: "nyxbot/getting-started/first-chat", title: "Your first NyxBot chat" },
          { slug: "nyxbot/getting-started/workspaces", title: "Workspaces" },
        ],
      },
    ],
  },
  {
    id: "ai",
    label: "AI clients (MCP)",
    blurb: "Give Claude Code, Cursor or Codex access to your services through MCP.",
    groups: [
      {
        group: "Get Started",
        pages: [
          { slug: "ai/getting-started/connect-your-agent", title: "Connect your agent" },
          { slug: "ai/getting-started/what-is-ai-access", title: "What is AI-assisted access" },
          { slug: "ai/getting-started/first-agent-call", title: "Your first agent call" },
        ],
      },
      {
        group: "Guides",
        pages: [
          { slug: "ai/guides/claude-code-cursor-codex", title: "Set up Claude Code, Cursor & Codex" },
          { slug: "ai/guides/openrouter", title: "Use OpenRouter through NyxID" },
          { slug: "ai/guides/mcp-proxy", title: "MCP proxy & tool discovery" },
          { slug: "ai/guides/agent-isolation", title: "Isolate agents with scoped keys" },
          { slug: "ai/guides/wrap-rest-api-as-mcp", title: "Wrap a REST API as MCP tools" },
          { slug: "ai/guides/approvals-for-agents", title: "Approvals for agents" },
          { slug: "ai/guides/llms-txt-playbook", title: "The llms.txt playbook" },
        ],
      },
    ],
  },
  {
    id: "web",
    label: "Studio",
    blurb: "Connect a service and verify its Agent Key in the dashboard.",
    groups: [
      {
        group: "Get Started",
        pages: [
          { slug: "web/getting-started/first-connection", title: "Your first Studio connection" },
          { slug: "web/getting-started/sign-up", title: "Sign up & sign in" },
        ],
      },
      {
        group: "Guides",
        pages: [
          { slug: "web/guides/manage-keys", title: "Manage keys & credentials" },
          { slug: "web/guides/openrouter", title: "Use OpenRouter through NyxID" },
          { slug: "web/guides/approvals", title: "Set up approvals" },
          { slug: "web/guides/organizations", title: "Share credentials across an org" },
          { slug: "web/guides/developer-apps", title: "Register a developer app" },
          { slug: "web/guides/connect-a-computer", title: "Connect your computer to a workspace" },
          { slug: "web/guides/channel-bots", title: "Connect a channel bot" },
          { slug: "web/guides/account-security", title: "Account & security" },
        ],
      },
    ],
  },
  {
    id: "cli",
    label: "CLI",
    blurb: "Sign in from a terminal and make your first read-only request.",
    groups: [
      {
        group: "Get Started",
        pages: [
          { slug: "cli/getting-started/install", title: "Install the CLI" },
          { slug: "cli/getting-started/authenticate", title: "Authenticate" },
          { slug: "cli/getting-started/first-connection", title: "Your first CLI request" },
        ],
      },
      {
        group: "Guides",
        pages: [
          { slug: "cli/guides/connect-a-service", title: "Connect an AI service" },
          { slug: "cli/guides/network", title: "Network, proxies and TLS" },
          { slug: "cli/guides/openrouter", title: "Use OpenRouter through NyxID" },
          { slug: "cli/guides/credential-node", title: "Set up a credential node" },
          { slug: "cli/guides/ssh-node", title: "Set up an SSH node" },
          { slug: "cli/guides/scoped-agent-keys", title: "Create scoped agent keys" },
          { slug: "cli/guides/organizations", title: "Manage organizations" },
          { slug: "cli/guides/channel-bots", title: "Connect a channel bot" },
        ],
      },
      {
        group: "Command reference",
        pages: [
          { slug: "cli/reference/nyxbot", title: "nyxid nyxbot" },
          { slug: "cli/reference/service", title: "nyxid service" },
          { slug: "cli/reference/api-key", title: "nyxid api-key" },
          { slug: "cli/reference/node", title: "nyxid node" },
          { slug: "cli/reference/ssh", title: "nyxid ssh" },
          { slug: "cli/reference/proxy", title: "nyxid proxy" },
          { slug: "cli/reference/catalog", title: "nyxid catalog" },
          { slug: "cli/reference/org", title: "nyxid org" },
          { slug: "cli/reference/mcp", title: "nyxid mcp" },
          { slug: "cli/reference/others", title: "Other commands" },
        ],
      },
    ],
  },
];

// Surface-agnostic groups, pinned to the bottom of every surface sidebar.
// (Developers — SDK/OAuth/API reference — joins this in Phase 2.)
export const DOCS_SHARED: readonly DocGroup[] = [
  {
    group: "Concepts",
    pages: [
      { slug: "shared/concepts/broker-model", title: "The broker model" },
      { slug: "shared/concepts/endpoints-keys-services", title: "Endpoints, keys & services" },
      { slug: "shared/concepts/the-proxy", title: "The proxy" },
      { slug: "shared/concepts/mcp-proxy", title: "The MCP proxy" },
      { slug: "shared/concepts/credential-nodes", title: "Credential nodes" },
      { slug: "shared/concepts/agent-isolation", title: "Agent isolation" },
      { slug: "shared/concepts/approvals", title: "Approvals" },
      { slug: "shared/concepts/organizations", title: "Organizations" },
      { slug: "shared/concepts/oauth-oidc", title: "OAuth & OIDC identity" },
      { slug: "shared/concepts/encryption", title: "Encryption & key management" },
    ],
  },
];

export function allDocPages(): DocPageRef[] {
  return [
    ...DOCS_TABS.flatMap((t) => t.groups.flatMap((g) => g.pages)),
    ...DOCS_SHARED.flatMap((g) => g.pages),
  ];
}

export function findDocPage(slug: string): DocPageRef | undefined {
  return allDocPages().find((p) => p.slug === slug);
}

export function storedDocTab(value: string | null): DocTabId {
  return DOCS_TABS.find((tab) => tab.id === value)?.id ?? "ai";
}

export function docTabLabel(slug: string): string {
  const id = docTabForSlug(slug);
  return DOCS_TABS.find((tab) => tab.id === id)?.label ?? "Concepts";
}

export function docTabForSlug(slug: string): DocTabId | "shared" {
  const seg = slug.split("/")[0];
  return DOCS_TABS.find((tab) => tab.id === seg)?.id ?? "shared";
}

/** The full sidebar for a surface: that tab's groups, plus the pinned shared groups. */
export function sidebarForTab(tabId: DocTabId): { surface: readonly DocGroup[]; shared: readonly DocGroup[] } {
  const tab = DOCS_TABS.find((t) => t.id === tabId);
  return { surface: tab?.groups ?? [], shared: DOCS_SHARED };
}
