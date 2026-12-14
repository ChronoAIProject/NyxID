import { describe, expect, it } from "vitest";
import { loginInventory, requestedRead } from "./__fixtures__/login-inventory";
import { emptyRequested } from "./login-permissions";
import {
  initialConsentScopes,
  removeOptionalExtras,
  reviewDraft,
} from "./login-consent";
import { newApiKeyDefaults } from "@/schemas/api-keys";
import type { RequestedPermissions } from "@/schemas/login-request";

describe("Agent Key consent", () => {
  it("requires a choice with no access hints", () => {
    expect(initialConsentScopes(emptyRequested())).toEqual([]);
    expect(
      initialConsentScopes({ ...emptyRequested(), permissions: ["proxy"] }),
    ).toEqual(["proxy"]);
  });

  it.each([
    { services: ["github"] },
    { service_permissions: ["repo:read"] },
    { service_permissions: ["github::repo:read"] },
  ])("adds only the proxy dependency for service filters %j", (filters) => {
    expect(initialConsentScopes({ ...emptyRequested(), ...filters })).toEqual([
      "proxy",
    ]);
  });

  it("classifies inherent read, implied write and retained draft changes", () => {
    const filters = { ...emptyRequested(), permissions: ["proxy"] };
    const review = reviewDraft(
      {
        ...newApiKeyDefaults(),
        scopes: ["admin", "proxy"],
      },
      {
        original: requestedRead,
        filters,
        inventory: loginInventory(),
        actor: "user",
      },
    );
    expect(review.entries).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          kind: "scope",
          scope: "read",
          category: "built-in",
        }),
        expect.objectContaining({
          kind: "scope",
          scope: "write",
          category: "dependency",
        }),
        expect.objectContaining({
          kind: "scope",
          scope: "admin",
          category: "removable",
        }),
      ]),
    );
    expect(review.retainedEdits).toBe(true);
    expect(review.filtersDiffer).toBe(true);
    expect(review.removableCount).toBe(1);
  });

  it("reports retained write after matching filters return to the original hints", () => {
    const original: RequestedPermissions = {
      ...emptyRequested(),
      permissions: ["proxy"],
    };
    const context = { original, inventory: loginInventory(), actor: "user" };
    const draft = {
      ...newApiKeyDefaults(),
      scopes: initialConsentScopes(original),
    };
    expect(
      reviewDraft(draft, { ...context, filters: original }).retainedEdits,
    ).toBe(false);

    const expanded: RequestedPermissions = {
      ...original,
      permissions: [...original.permissions, "write"],
    };
    draft.scopes.push("write");
    expect(reviewDraft(draft, { ...context, filters: expanded })).toMatchObject({
      filtersDiffer: true,
      retainedEdits: false,
    });

    expect(reviewDraft(draft, { ...context, filters: original })).toMatchObject({
      filtersDiffer: false,
      retainedEdits: true,
      removableCount: 1,
      grant: { scopes: "proxy write" },
    });
  });

  it("identifies a missing proxy scope and a missing node for a chosen connection", () => {
    const inventory = loginInventory();
    inventory.connections = inventory.connections.map((connection) => ({
      ...connection,
      node_id: "node",
    }));
    inventory.options.nodes = [{ id: "node", name: "Desk", owner_id: "user" }];
    const filters = { ...emptyRequested(), services: ["github"] };
    const review = reviewDraft(
      {
        ...newApiKeyDefaults(),
        scopes: ["read"],
        allowed_service_ids: ["svc"],
      },
      { original: filters, filters, inventory, actor: "user" },
    );
    expect(review.comparison.matches).toBe(false);
    expect(review.missing).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ kind: "scope", scope: "proxy" }),
        expect.objectContaining({
          kind: "node",
          group: "github",
          id: "node",
          name: "Desk",
        }),
      ]),
    );
  });

  it("exposes an unreported provider grant and keeps it outside the removable extras count", () => {
    const inventory = loginInventory();
    inventory.connections = inventory.connections.map((connection) => ({
      ...connection,
      granted_scopes: null,
    }));
    const filters = { ...emptyRequested(), services: ["github"] };
    const review = reviewDraft(
      {
        ...newApiKeyDefaults(),
        scopes: ["proxy"],
        allowed_service_ids: ["svc"],
      },
      { original: filters, filters, inventory, actor: "user" },
    );
    expect(review.entries).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          kind: "provider",
          connectionId: "svc",
          category: "unknown",
        }),
      ]),
    );
    expect(review.removableCount).toBe(0);
    expect(review.comparison.exact).toBe(false);
  });
});

describe("remove optional extras", () => {
  it("materializes only already-effective eligible connections and node access", () => {
    const inventory = loginInventory();
    const source = inventory.connections[0]!;
    inventory.connections = [
      { ...source, node_id: "desk" },
      { ...source, id: "second" },
      { ...source, id: "inactive", is_active: false },
      { ...source, id: "unrelated", catalog_service_slug: "other" },
      { ...source, id: "foreign", owner_id: "org" },
    ];
    inventory.options.services = inventory.connections.map(
      ({ id, label, owner_id }) => ({
        id,
        name: label,
        owner_id: owner_id ?? "user",
        auto_connected: id === "second",
      }),
    );
    inventory.options.nodes = [
      { id: "desk", name: "Desk", owner_id: "user" },
      { id: "extra", name: "Other node", owner_id: "user" },
    ];
    const draft = {
      ...newApiKeyDefaults(),
      name: "Runner",
      scopes: ["proxy", "admin"],
      allow_all_services: true,
      allow_auto_connected_services: true,
      allow_all_nodes: true,
      rate_limit_per_second: 5,
    } satisfies ReturnType<typeof newApiKeyDefaults>;
    const filters = { ...emptyRequested(), services: ["github"] };
    const context = { original: filters, filters, inventory, actor: "user" };
    const reduced = removeOptionalExtras(draft, context);
    expect(reduced).toEqual({
      ...draft,
      scopes: ["proxy"],
      allow_all_services: false,
      allow_auto_connected_services: false,
      allow_all_nodes: false,
      allowed_service_ids: ["svc", "second", "foreign"],
      allowed_node_ids: ["desk"],
    });
    expect(removeOptionalExtras(reduced, context)).toEqual(reduced);
    expect(inventory.connections[0]!.granted_scopes).toEqual(["repo:read"]);
    const orgDraft = { ...draft, target_org_id: "org" };
    expect(removeOptionalExtras(orgDraft, context)).toMatchObject({
      allowed_service_ids: ["foreign"],
      allowed_node_ids: [],
    });
  });

  it("keeps a selected bare-scope connection without adding missing proxy or node access", () => {
    const inventory = loginInventory();
    inventory.connections = inventory.connections.map((connection) => ({
      ...connection,
      node_id: "desk",
    }));
    inventory.options.nodes = [{ id: "desk", name: "Desk", owner_id: "user" }];
    const filters = { ...emptyRequested(), service_permissions: ["repo:read"] };
    const context = { original: filters, filters, inventory, actor: "user" };
    const reduced = removeOptionalExtras(
      {
        ...newApiKeyDefaults(),
        scopes: ["admin"],
        allowed_service_ids: ["svc"],
      },
      context,
    );
    expect(reduced).toMatchObject({
      scopes: ["read"],
      allowed_service_ids: ["svc"],
      allowed_node_ids: [],
    });
    expect(reviewDraft(reduced, context).missing).toEqual(
      expect.arrayContaining([
        { kind: "scope", scope: "proxy" },
        { kind: "node", group: "github", id: "desk", name: "Desk" },
      ]),
    );
  });

  it("keeps requested write when removing admin that supplied it", () => {
    const filters = { ...emptyRequested(), permissions: ["write"] };
    const context = {
      original: filters,
      filters,
      inventory: loginInventory(),
      actor: "user",
    };
    const reduced = removeOptionalExtras(
      { ...newApiKeyDefaults(), scopes: ["admin"] },
      context,
    );
    expect(reduced.scopes).toEqual(["write"]);
    expect(reviewDraft(reduced, context).missing).toEqual([]);
    expect(removeOptionalExtras(reduced, context)).toEqual(reduced);
  });

  it.each([
    { requested: ["admin"], selected: ["admin"], reduced: ["admin"] },
    { requested: ["admin", "write"], selected: ["admin"], reduced: ["admin"] },
    { requested: [], selected: ["admin"], reduced: ["read"] },
    { requested: ["write"], selected: ["read"], reduced: ["read"] },
    { requested: ["write"], selected: ["admin", "write"], reduced: ["write"] },
  ] as const)(
    "reduces selected scopes $selected to $reduced for matching filters $requested",
    ({ requested, selected, reduced }) => {
      const original = emptyRequested();
      const filters = { ...original, permissions: [...requested] };
      const result = removeOptionalExtras(
        { ...newApiKeyDefaults(), scopes: [...selected] },
        { original, filters, inventory: loginInventory(), actor: "user" },
      );
      expect(result.scopes).toEqual(reduced);
    },
  );
});
