import { act, render, screen, waitFor, within } from "@testing-library/react";
import { useSyncExternalStore } from "react";
import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from "@tanstack/react-router";
import userEvent from "@testing-library/user-event";
import { SkillsetOverview } from "@/components/assistant/skillset-overview";
import { useAuthStore } from "@/stores/auth-store";
import { parseAssistantSearch } from "@/lib/assistant/search";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { catalogTemplates } from "@/test/skill-template-catalog";
import { AssistantLearnPage } from "./assistant-learn";
const { useFeature } = vi.hoisted(() => ({ useFeature: vi.fn<(flag: string) => boolean>() }));
let catalogReady = true;
let catalogState: { data?: typeof catalogTemplates; isError?: boolean } | undefined;
const refetch = vi.fn();
const catalogEvents = new EventTarget();
function subscribe(listener: () => void) {
  catalogEvents.addEventListener("change", listener);
  return () => catalogEvents.removeEventListener("change", listener);
}
vi.mock("@/hooks/use-skill-templates", () => ({
  useSkillTemplates: () => {
    const ready = useSyncExternalStore(subscribe, () => catalogReady);
    return { data: ready ? catalogTemplates : undefined, isPending: !ready, isError: false, refetch, ...catalogState };
  },
}));
vi.mock("@/lib/assistant/assistant-http", () => ({
  assistantJson: async () => ({
    kind: "skill", template: { slug: catalogTemplates[0]!.slug, title: catalogTemplates[0]!.title() },
    reference: { source: "ornn", skill_id: "fixture", name: "fixture", version: "1", sha256: "a".repeat(64) },
    description: "Fixture description", size_bytes: 10, binding_revision: 7,
  }),
}));
async function open(path = "/assistant/learn") {
  const root = createRootRoute({ component: () => <><button>Global navigation</button><Outlet /></> });
  const learn = createRoute({ getParentRoute: () => root, path: "/assistant/learn", component: () => <div className="shell-page-content"><AssistantLearnPage /></div> });
  const preview = createRoute({ getParentRoute: () => root, path: "/assistant", validateSearch: parseAssistantSearch, component: () => <SkillsetOverview template={catalogTemplates[0]!} setupId={"1".repeat(32)} fromLearn /> });
  const router = createRouter({ routeTree: root.addChildren([learn, preview]), history: createMemoryHistory({ initialEntries: [path] }) });
  await router.load();
  render(<RouterProvider router={router} />);
  return router;
}

vi.mock("@/hooks/use-feature-flag", () => ({ useFeature }));
afterEach(() => useAuthStore.setState({ user: null }));
beforeEach(() => {
  useAuthStore.setState({ user: { id: "owner" } as NonNullable<ReturnType<typeof useAuthStore.getState>["user"]> });
  catalogReady = true; catalogState = undefined; refetch.mockClear(); useFeature.mockImplementation((flag) => flag === FEATURE_FLAG.NYXAGENT_ENGINE); });
it("shows only the current database catalog tasks and categories", async () => {
  await open();
  const browse = within(screen.getByRole("region", { name: "Browse by task" }));
  expect(browse.getAllByRole("link", { name: "Try this" })).toHaveLength(2);
  for (const category of ["Research", "Operations"]) expect(browse.getByRole("region", { name: category })).toBeVisible();
  expect(browse.getByText("Export")).toBeVisible();
});
it("links every task directly to the common workspace overview with no modal or starter", async () => {
  await open();
  for (const template of catalogTemplates) {
    const heading = screen.getAllByRole("heading", { name: template.title() }).at(-1)!;
    const card = heading.closest("li")!;
    expect(within(card).getByRole("link", { name: "Try this" })).toHaveAttribute("href", `/assistant?skill=${template.slug}&from=learn`);
  }
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.queryByRole("textbox")).toBeNull();
});
it("opens with the workspace page header", async () => {
  await open();
  expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("See what NyxBot can do.");
  expect(screen.getByText("Workspace · Learn")).toBeVisible();
});
it("offers Retry under Browse by task when the catalog fails, and keeps the guides", async () => {
  catalogState = { data: undefined, isError: true };
  await open();
  const alert = within(screen.getByRole("region", { name: "Browse by task" })).getByRole("alert");
  expect(alert).toHaveTextContent("Templates are unavailable right now");
  await userEvent.click(within(alert).getByRole("button", { name: "Retry" }));
  expect(refetch).toHaveBeenCalledOnce();
  expect(screen.getByRole("link", { name: /Usage guides/ })).toBeVisible();
});
it("says so when the catalog is empty", async () => {
  catalogState = { data: [] };
  await open();
  expect(screen.getByRole("status")).toHaveTextContent("No templates are available yet");
  expect(screen.queryByRole("navigation", { name: "Browse by task" })).toBeNull();
});
it("retains the workspace tour and setup guides", async () => {
  await open();
  expect(screen.getByRole("link", { name: /Workspace tour/ })).toHaveAttribute("href", "/assistant?tour=true");
  expect(screen.getByRole("link", { name: /Usage guides/ })).toHaveAttribute("href", "/docs");
});
it("keeps the guides available without fetching private templates when the engine is disabled", async () => {
  useFeature.mockReturnValue(false); await open();
  expect(screen.queryAllByRole("link", { name: "Try this" })).toHaveLength(0);
  expect(screen.queryByRole("link", { name: /Workspace tour/ })).toBeNull();
});


it("scrolls a fresh category URL to its heading after the catalog arrives", async () => {
  catalogReady = false;
  const scroll = vi.spyOn(Element.prototype, "scrollIntoView");
  try {
    await open("/assistant/learn#learn-operations");
    await screen.findByRole("status");
    await act(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
    expect(screen.queryByRole("heading", { name: "Operations" })).toBeNull();
    act(() => { catalogReady = true; catalogEvents.dispatchEvent(new Event("change")); });
    const heading = await screen.findByRole("heading", { name: "Operations" });
    expect(scroll.mock.instances).toContain(heading);
  } finally { scroll.mockRestore(); }
});

it.each(["preview Back", "browser Back"])("restores category, scroll offset and exact opener on %s", async (action) => {
  const router = await open();
  await userEvent.click(screen.getByRole("link", { name: "Research" }));
  const opener = within(screen.getByRole("region", { name: "Research" })).getByRole("link", { name: "Try this" });
  opener.closest(".shell-page-content")!.scrollTop = 428;
  opener.focus();
  await userEvent.keyboard("{Enter}");
  const back = await screen.findByRole("link", { name: "Back" });
  if (action === "preview Back") await userEvent.click(back);
  else act(() => router.history.back());
  const card = within(await screen.findByRole("region", { name: "Research" })).getByRole("link", { name: "Try this" });
  expect(router.state.location.hash).toBe("learn-research");
  expect(card.closest(".shell-page-content")!.scrollTop).toBe(428);
  expect(card).toHaveFocus();
});

it("moves keyboard focus into the template preview on entry", async () => {
  await open();
  const featured = screen.getByRole("region", { name: "Featured template" });
  within(featured).getByRole("link", { name: "Try this" }).focus();
  await userEvent.keyboard("{Enter}");
  const start = await screen.findByRole("button", { name: "Start skill" });
  await waitFor(() => expect(screen.getByRole("region", { name: catalogTemplates[0]!.title() })).toHaveFocus());
  await userEvent.tab();
  expect(start).toHaveFocus();
});
