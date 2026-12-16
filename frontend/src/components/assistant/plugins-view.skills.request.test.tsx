import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { PluginsView } from "./plugins-view";
import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";

// The Skills tab through the real skill hooks, schemas and request path
// (assistantJson -> fetch -> ApiError). Only the agent roster and the
// connectors tab's data hooks are stubbed.
const roster = vi.hoisted(() => ({
  agents: [
    { id: "nyxbot", kind: "nyxbot", name: "NyxBot", display_name: null, status: "idle", can_maintain: true },
    { id: "writer", kind: "specialist", name: "writer", display_name: "Writer", status: "idle", can_maintain: true },
    { id: "gone", kind: "specialist", name: "gone", display_name: null, status: "destroyed", can_maintain: true },
  ],
}));
vi.mock("@/hooks/use-nyxbot-agents", () => ({
  useNyxBotAgents: () => ({ data: { agents: roster.agents }, isPending: false, error: null }),
}));
// The connectors tab's Advanced setup link is a router Link.
vi.mock("@tanstack/react-router", () => ({
  Link: ({ children, className, to, search, ...rest }: import("react").AnchorHTMLAttributes<HTMLAnchorElement> & { readonly to?: string; readonly search?: Record<string, unknown> }) => (
    <a href="#" className={className} data-to={to} data-search={JSON.stringify(search)} {...rest}>{children}</a>
  ),
}));
vi.mock("@/hooks/use-keys", () => ({
  useKeys: () => ({ data: [], isLoading: false, error: null, refetch: vi.fn() }),
}));

vi.mock("@/hooks/use-plugin-catalog", () => ({
  usePluginCatalog: () => ({}),
  useModelCatalog: () => ({}),
  useConnectedCatalog: () => ({}),
}));

const root = "/api/v1/assistant/nyxagent";
const pin = (id: string, name: string, version: string, sha: string) =>
  ({ source: "ornn", skill_id: id, name, version, sha256: sha.repeat(64), dependencies: [] });
type Reply = { status: number; body: unknown };
let pins: Record<string, Array<ReturnType<typeof pin>>>;
let putFailure: Reply | undefined;
let fetchMock: ReturnType<typeof vi.fn>;

const json = ({ status, body }: Reply) =>
  new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });

beforeEach(() => {
  globalThis.__nyxidAssistantHttpMock = undefined;
  useAuthStore.setState({ user: { id: "owner", capabilities: { enabled_features: [] } } as unknown as User });
  pins = { nyxbot: [pin("research", "research", "1.0.0", "a")], writer: [] };
  putFailure = undefined;
  fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
    const method = init?.method ?? "GET";
    const skills = /^\/api\/v1\/assistant\/nyxagent\/agents\/([^/]+)\/skills$/.exec(url);
    if (skills && method === "GET") {
      const id = skills[1]!;
      return json({ status: 200, body: { agent_id: id, revision: 7, skills: pins[id] ?? [], metadata: {} } });
    }
    if (skills && method === "PUT") {
      if (putFailure) return json(putFailure);
      const sent = JSON.parse(String(init!.body)) as { skills: Array<ReturnType<typeof pin>> };
      pins[skills[1]!] = sent.skills;
      return json({ status: 200, body: { agent_id: skills[1], revision: 8, skills: sent.skills, metadata: {} } });
    }
    if (url === `${root}/skills/catalog?q=&page=1`) return json({ status: 200, body: { page: 1, total_pages: 1, items: [] } });
    if (url === `${root}/skills/catalog?q=paged&page=1` || url === `${root}/skills/catalog?q=paged&page=2`) {
      const page = Number(url.slice(-1));
      return json({ status: 200, body: { page, total_pages: 2, items: [
        { id: `skill-${page}`, name: `Skill ${page}`, description: "Example" },
      ] } });
    }
    if (url === `${root}/skills/catalog?q=writing&page=1`) {
      return json({ status: 200, body: { page: 1, total_pages: 1, items: [
        { id: "research", name: "research", description: "Research guide" },
        { id: "style", name: "style", description: "House style" },
      ] } });
    }
    if (url === `${root}/skills/catalog?skill=style&page=1`) {
      return json({ status: 200, body: { page: 1, total_pages: 1, items: [
        { version: "3.0.0", sha256: "c".repeat(64), deprecated: true },
        { version: "2.1.0", sha256: "b".repeat(64), deprecated: false },
      ] } });
    }
    if (url === `${root}/skills/catalog?skill=style&version=2.1.0`) {
      return json({ status: 200, body: { reference: pin("style", "style", "2.1.0", "b"), description: "House style", size_bytes: 900 } });
    }
    return json({ status: 404, body: { error: "not_found", error_code: 1004, message: "Not found" } });
  });
  vi.stubGlobal("fetch", fetchMock);
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  useAuthStore.setState({ user: null });
});

async function openSkills() {
  const user = userEvent.setup();
  render(<QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 }, mutations: { retry: false } } })}>
    <PluginsView />
  </QueryClientProvider>);
  await user.click(screen.getByRole("tab", { name: "Skills" }));
  await screen.findByRole("searchbox");
  return user;
}

function puts(agent: string) {
  return fetchMock.mock.calls
    .filter(([url, init]) => url === `${root}/agents/${agent}/skills` && (init as RequestInit | undefined)?.method === "PUT")
    .map(([, init]) => JSON.parse(String((init as RequestInit).body)) as unknown);
}

it("manages NyxBot by default and lists its attached skills", async () => {
  await openSkills();
  expect(screen.getByRole("radio", { name: "NyxBot" })).toHaveAttribute("aria-checked", "true");
  const list = await screen.findByRole("region", { name: "Attached to NyxBot · 1/16" });
  expect(within(list).getByRole("heading", { name: "Attached to NyxBot" })).toBeVisible();
  expect(within(list).getByText("research")).toBeVisible();
  expect(within(list).getByText("1.0.0")).toBeVisible();
});

it("keeps the picker mounted while switching agents", async () => {
  const user = await openSkills();
  const picker = screen.getByRole("radiogroup", { name: "Agent for skills" });
  // Destroyed agents keep their pins but are not offered for changes.
  expect(screen.queryByRole("radio", { name: "gone" })).not.toBeInTheDocument();
  await user.click(screen.getByRole("radio", { name: "Writer" }));
  expect(screen.getByRole("radiogroup", { name: "Agent for skills" })).toBe(picker);
  expect(within(picker).getByRole("radio", { name: "Writer" })).toHaveAttribute("aria-checked", "true");
  expect(await screen.findByRole("region", { name: "Attached to Writer · 0/16" })).toBeVisible();
});

it("marks attached catalog skills and attaches others at an exact version and sha256", async () => {
  const user = await openSkills();
  await screen.findByRole("region", { name: "Attached to NyxBot · 1/16" });
  await user.type(screen.getByPlaceholderText("Find a skill, like “weekly report”"), "writing");
  // An attached catalog result opens the agent's existing skill settings.
  expect(await screen.findByText("Research guide")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Attach research" })).not.toBeInTheDocument();
  expect(screen.getByRole("link", { name: "View research" })).toHaveAttribute("data-search", JSON.stringify({ agent: "nyxbot", details: "skills" }));
  await user.click(screen.getByRole("button", { name: "Attach style" }));
  await waitFor(() => expect(puts("nyxbot")).toHaveLength(1));
  // The newest non-deprecated version, pinned from its verified preview.
  expect(puts("nyxbot")[0]).toEqual({
    expected_revision: 7,
    // Pins parse with an explicit enabled state; the server accepts it with the flag off.
    skills: [
      { ...pin("research", "research", "1.0.0", "a"), disabled: false },
      { ...pin("style", "style", "2.1.0", "b"), disabled: false },
    ],
  });
  expect(await screen.findByRole("region", { name: "Attached to NyxBot · 2/16" })).toBeVisible();
  expect(screen.queryByRole("button", { name: "Attach style" })).not.toBeInTheDocument();
});

it("detaches a pin with the observed revision", async () => {
  const user = await openSkills();
  await user.click(await screen.findByRole("button", { name: "Detach research" }));
  await waitFor(() => expect(puts("nyxbot")).toEqual([{ expected_revision: 7, skills: [] }]));
  expect(await screen.findByText("No skills attached")).toBeVisible();
});

it("shows a refused change", async () => {
  putFailure = { status: 409, body: { error: "conflict", error_code: 1009, message: "Agent skills changed; reload and try again" } };
  const user = await openSkills();
  await user.click(await screen.findByRole("button", { name: "Detach research" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Agent skills changed; reload and try again");
  expect(screen.getByText("research")).toBeVisible();
});

it("browses the real empty catalog query and keeps the 16-skill cap", async () => {
  pins.nyxbot = Array.from({ length: 16 }, (_, i) => pin(`pin-${i}`, `Skill ${i}`, "1.0.0", "a"));
  const user = await openSkills();
  expect(await screen.findByRole("region", { name: "Attached to NyxBot · 16/16" })).toBeVisible();
  expect(fetchMock).toHaveBeenCalledWith(`${root}/skills/catalog?q=&page=1`, expect.anything());
  expect(screen.getByText("This agent already has 16 skills. Detach one first.")).toBeVisible();
  await user.type(screen.getByPlaceholderText("Find a skill, like “weekly report”"), "writing");
  expect(await screen.findByRole("button", { name: "Attach style" })).toBeDisabled();
  expect(puts("nyxbot")).toEqual([]);
});

it("loads the next skill page on intersection and renders solid cards", async () => {
  const user = await openSkills();
  let showMore: () => void = () => { throw new Error("Missing sentinel"); };
  vi.stubGlobal("IntersectionObserver", class {
    constructor(callback: (entries: { isIntersecting: boolean }[]) => void) {
      showMore = () => callback([{ isIntersecting: true }]);
    }
    observe() {}
    disconnect() {}
  });
  await user.type(screen.getByRole("searchbox"), "paged");
  expect(await screen.findByText("Skill 1")).toBeVisible();
  expect(screen.queryByText("Skill 2")).toBeNull();
  showMore();
  expect(await screen.findByText("Skill 2")).toBeVisible();
  expect(screen.getByText("End of results")).toBeVisible();
  for (const card of screen.getAllByRole("article")) {
    expect(card.outerHTML).not.toContain("backdrop-blur");
  }
});
