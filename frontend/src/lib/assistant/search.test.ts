import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import { describe, expect, it } from "vitest";
import { parseAssistantSearch } from "./search";
import { workspaceChatSearch } from "./workspace-chat";

it("limits workspace chat addresses to a local agent, a NyxAgent thread or the private setup draft", () => {
  const id = "a".repeat(32);
  expect(workspaceChatSearch("agent:local")).toEqual({ agent: "local" });
  expect(workspaceChatSearch(`nyxa-${id}`)).toEqual({ c: `nyxa-${id}` });
  expect(workspaceChatSearch("setup")).toEqual({ draft: true, from: "workspaces" });
  for (const value of [null, [], 1, "agent:", "agent:local&draft=true", "nyxa-1", `org-guest-${id}`, `nyxg-${id}`, `direct-${id}`]) {
    expect(workspaceChatSearch(value)).toBeUndefined();
  }
});

describe("parseAssistantSearch", () => {
  it("uses the workspace draft only for a new private NyxBot chat", () => {
    const draft = { draft: true, from: "workspaces" };
    expect(parseAssistantSearch(draft)).toEqual(draft);
    for (const other of [{ c: "conversation" }, { g: "group" }, { agent: "specialist" }]) {
      expect(parseAssistantSearch({ ...draft, ...other }).from).toBeUndefined();
    }
  });

  it("keeps a conversation id", () => {
    expect(parseAssistantSearch({ c: "conv-1" })).toEqual({ c: "conv-1" });
  });

  it("accepts draft as a boolean and as the string a typed URL produces", () => {
    expect(parseAssistantSearch({ draft: true })).toEqual({ draft: true });
    expect(parseAssistantSearch({ draft: "true" })).toEqual({ draft: true });
  });

  it("preserves only the dev HTTP fixture marker", () => {
    expect(parseAssistantSearch({ mock: "1" })).toEqual({ mock: 1 });
    expect(parseAssistantSearch({ mock: 1 })).toEqual({ mock: 1 });
    expect(parseAssistantSearch({ mock: "true" })).toEqual({});
  });

  it("keeps an agent and a group", () => {
    expect(parseAssistantSearch({ agent: "a1", g: "nyxg-1" })).toEqual({
      agent: "a1",
      g: "nyxg-1",
    });
    expect(parseAssistantSearch({ g: "" })).toEqual({});
  });

  it("routes server-emitted group destinations through the same crew selection as g", () => {
    for (const group of [`nyxg-${"a".repeat(32)}`, `nyxg-${"B".repeat(32)}`]) {
      expect(parseAssistantSearch({ c: group })).toEqual({ g: group });
      expect(parseAssistantSearch({ c: group, g: "explicit-group" })).toEqual({ g: "explicit-group" });
      expect(parseAssistantSearch({ c: group, draft: true })).toEqual({ c: group, draft: true });
    }
    for (const c of ["aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", `nyxg-${"a".repeat(31)}`, `nyxg-${"z".repeat(32)}`, `nyxa-${"a".repeat(32)}`]) {
      expect(parseAssistantSearch({ c })).toEqual({ c });
    }
  });

  it("keeps a linked agent details section for supported sheet tabs", () => {
    expect(parseAssistantSearch({ agent: "a1", details: "grants" })).toEqual({
      agent: "a1",
      details: "grants",
    });
    expect(parseAssistantSearch({ c: "conv-1", details: "skills" })).toEqual({
      c: "conv-1",
      details: "skills",
    });
    for (const details of ["overview", "memory", "channels"]) {
      expect(parseAssistantSearch({ agent: "a1", details })).toEqual({ agent: "a1", details });
    }
    for (const invalid of ["", "unknown", "GRANTS", 1, true, ["grants"]]) {
      expect(parseAssistantSearch({ agent: "a1", details: invalid })).toEqual({ agent: "a1" });
    }
  });

  it("drops junk rather than letting it reach the page", () => {
    expect(parseAssistantSearch({ c: 42, draft: "yes", other: "x" })).toEqual(
      {},
    );
  });

  it("preserves a machine target only in Access, including server-linked groups", () => {
    const group = `nyxg-${"a".repeat(32)}`;
    expect(parseAssistantSearch({ agent: "a1", details: "grants", machine: "node-1", c: group }))
      .toEqual({ agent: "a1", details: "grants", machine: "node-1", g: group });
    for (const details of [undefined, "overview", "skills", "memory", "channels"]) {
      expect(parseAssistantSearch({ details, machine: "node-1" })).not.toHaveProperty("machine");
    }
    for (const machine of ["", 1, true, ["node-1"]]) {
      expect(parseAssistantSearch({ details: "grants", machine })).toEqual({ details: "grants" });
    }
  });
});

/**
 * The page's stubbed-router tests cannot see this seam: whether a real
 * router actually round-trips `{ draft: true }` through the URL and back.
 * A param silently dropped by `validateSearch`, or serialized to something
 * `parseAssistantSearch` no longer recognises, would leave "New chat"
 * navigating to a URL that reads as "no draft" — the exact dead-button
 * symptom this change fixes, reintroduced one layer down.
 */
function buildAssistantRouter(initialUrl: string) {
  const rootRoute = createRootRoute();
  const assistantRoute = createRoute({
    path: "/assistant",
    getParentRoute: () => rootRoute,
    validateSearch: parseAssistantSearch,
    component: () => null,
  });
  return createRouter({
    routeTree: rootRoute.addChildren([assistantRoute]),
    history: createMemoryHistory({ initialEntries: [initialUrl] }),
  });
}

describe("/assistant search round-trip through a real router", () => {
  it("survives a navigate to the draft state", async () => {
    const router = buildAssistantRouter("/assistant");
    await router.load();

    await router.navigate({ to: "/assistant", search: { draft: true } });
    await router.invalidate();

    const search = router.state.location.search as Record<string, unknown>;
    expect(parseAssistantSearch(search).draft).toBe(true);
    expect(router.state.location.searchStr).toContain("draft");
  });

  it("swaps the draft for a conversation id", async () => {
    const router = buildAssistantRouter("/assistant?draft=true");
    await router.load();
    expect(
      parseAssistantSearch(
        router.state.location.search as Record<string, unknown>,
      ).draft,
    ).toBe(true);

    await router.navigate({
      to: "/assistant",
      search: { c: "conv-new" },
      replace: true,
    });
    await router.invalidate();

    const search = parseAssistantSearch(
      router.state.location.search as Record<string, unknown>,
    );
    expect(search.c).toBe("conv-new");
    expect(search.draft).toBeUndefined();
  });

  it("round-trips a server agent-details link and drops the section on close", async () => {
    // The exact path `AssistantPage::AgentDetails { agent, tab }` builds.
    const router = buildAssistantRouter("/assistant?agent=a1&details=grants");
    await router.load();
    expect(
      parseAssistantSearch(router.state.location.search as Record<string, unknown>),
    ).toEqual({ agent: "a1", details: "grants" });

    await router.navigate({ to: "/assistant", search: { c: "conv-1", agent: "a1" } });
    await router.invalidate();
    const closed = parseAssistantSearch(router.state.location.search as Record<string, unknown>);
    expect(closed).toEqual({ c: "conv-1", agent: "a1" });
    expect(closed.details).toBeUndefined();
  });

  it("round-trips a group id", async () => {
    const router = buildAssistantRouter("/assistant");
    await router.load();
    await router.navigate({ to: "/assistant", search: { g: "nyxg-abc123" } });
    await router.invalidate();
    expect(
      parseAssistantSearch(router.state.location.search as Record<string, unknown>),
    ).toEqual({ g: "nyxg-abc123" });
  });

  it("round-trips the numeric mock marker without quoting it", async () => {
    const router = buildAssistantRouter("/assistant?mock=1");
    await router.load();

    await router.navigate({
      to: "/assistant",
      search: { c: "nyxid-chat-mock-1", mock: 1 },
      replace: true,
    });
    await router.invalidate();

    expect(router.state.location.searchStr).toContain("mock=1");
    expect(router.state.location.searchStr).not.toContain("%22");
    expect(
      parseAssistantSearch(
        router.state.location.search as Record<string, unknown>,
      ),
    ).toEqual({ c: "nyxid-chat-mock-1", mock: 1 });
  });
});

it("accepts UUID card links while preserving the other search fields", () => {
  const card = "12345678-1234-4123-8123-123456789012";
  expect(parseAssistantSearch({ c: "nyxa-hidden", card, panel: "settings", panelTab: "profile" }))
    .toEqual({ c: "nyxa-hidden", card, panel: "settings", panelTab: "profile" });
  for (const invalid of ["", "bad", "<script>", 1, `${card}/extra`]) {
    expect(parseAssistantSearch({ card: invalid })).toEqual({});
  }
});

it("round-trips one connection only inside the agent Channels tab", async () => {
  const connection = "11111111-1111-4111-8111-111111111111";
  const router = buildAssistantRouter(`/assistant?agent=redqueen&details=channels&connection=${connection}`);
  await router.load();
  expect(parseAssistantSearch(router.state.location.search)).toEqual({ agent: "redqueen", details: "channels", connection });
  expect(parseAssistantSearch({ details: "overview", connection }).connection).toBeUndefined();
  expect(parseAssistantSearch({ details: "channels", connection: "invalid" }).connection).toBeUndefined();
});

it("keeps machine and server group targets ahead of gallery launches", () => {
  const setup = { skill: "research-paper-writing-rigor", skillSetup: "a".repeat(32) };
  const group = `nyxg-${"a".repeat(32)}`;
  expect(parseAssistantSearch(setup)).toEqual(setup);
  expect(parseAssistantSearch({ ...setup, c: group })).toEqual({ g: group });
  expect(parseAssistantSearch({ ...setup, g: group })).toEqual({ g: group });
  expect(parseAssistantSearch({ ...setup, c: group, g: "explicit" })).toEqual({ g: "explicit" });
  expect(parseAssistantSearch({ ...setup, c: group, draft: "true" })).toEqual({ c: group, draft: true });
  expect(parseAssistantSearch({ ...setup, machine: "node-1" })).toEqual({});
  expect(parseAssistantSearch({ ...setup, details: "grants", machine: "node-1" }))
    .toEqual({ details: "grants", machine: "node-1" });
});

it("retains the run selection only for conversation links with a valid run ID", () => {
  const run = "b8abb8bb-30a0-4711-9000-010101010101";
  expect(parseAssistantSearch({ c: "thread", run })).toEqual({ c: "thread", run });
  expect(parseAssistantSearch({ run })).toEqual({});
  expect(parseAssistantSearch({ c: "thread", run: "junk" })).toEqual({ c: "thread" });
});
