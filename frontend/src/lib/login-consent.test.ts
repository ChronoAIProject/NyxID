import { describe, expect, it } from "vitest";
import { loginInventory, requestedRead } from "./__fixtures__/login-inventory";
import { emptyRequested } from "./login-permissions";
import { initialConsentScopes, reviewDraft } from "./login-consent";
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
