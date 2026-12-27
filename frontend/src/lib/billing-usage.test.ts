import { appI18n } from "@/i18n";
import { afterEach, describe, expect, it } from "vitest";
import { billingRow } from "@/test/billing-fixture";
import { billingUsageRowSchema } from "@/schemas/billing";
import { groupRows, metricFamily, serviceSlugResolver, usageStatus } from "./billing-usage";

it("groups usage by service operation and labels base-priced requests", () => {
  const catalog = [{ slug: "api-twitter", name: "X", inference: null }];
  const row = (operation: string | null, estimated: number) =>
    billingUsageRowSchema.parse(
      billingRow({
        service_slug: "api-twitter",
        service_id: "x",
        metric: "requests",
        lago_metric_code: operation
          ? `platform_svc_api-twitter_byok_op_${operation}`
          : "platform_svc_api-twitter_byok",
        operation,
        estimated_credits_micros: estimated,
      }),
    );
  const base = row(null, 5);
  const { operation: _omitted, ...withoutOperation } = row(null, 1);
  void _omitted;
  const omitted = billingUsageRowSchema.parse(withoutOperation);
  const named = row("get_me", 10);
  const groups = groupRows(catalog, [named, named, base, omitted], "operation");
  expect(groups.map((group) => [group.key, group.name, group.rows])).toEqual([
    ["x:get_me", "X · get_me", [named, named]],
    ["x:", "X · Base price", [base, omitted]],
  ]);
});

it("identifies org-funded channel guest usage without exposing the sender", () => {
  const base = billingUsageRowSchema.parse(
    billingRow({ api_key_id: "member-key", api_key_name: "Member agent" }),
  );
  const guest = billingUsageRowSchema.parse({
    ...base,
    api_key_id: "guest-key",
    org_channel_guest: {
      channel_id: "12345678-binding",
      sender_hash: "private-sender-hash",
    },
  });
  const groups = groupRows(
    [],
    [base, guest, { ...guest, api_key_id: "setup-key" }],
    "agent",
  );
  expect(groups.map((group) => group.name)).toContain("Member agent");
  const visitors = groups.find(
    (group) => group.name === "Channel guests · 12345678",
  );
  expect(visitors?.rows).toHaveLength(2);
  expect(
    groups.every((group) => !group.name.includes("private-sender-hash")),
  ).toBe(true);
});

it("shows strict model token units in the token usage and allowance group", () => {
  for (const metric of [
    "reasoning_tokens",
    "image_input_tokens",
    "image_output_tokens",
    "audio_input_tokens",
    "audio_output_tokens",
  ]) {
    expect(metricFamily(metric)).toBe("Tokens");
  }
});

it("labels platform-model usage with the exact public model ID", () => {
  const rows = ["nyxid/gemini-3-pro", "nyxid/claude-opus-5-5"].map((model) => billingUsageRowSchema.parse(billingRow({ model, service_slug: "logical-model-offering" })));
  expect(groupRows([], rows, "model").map((g) => g.name).sort()).toEqual(["nyxid/claude-opus-5-5", "nyxid/gemini-3-pro"]);
});


describe("permanent usage rows", () => {
  it("keeps an older rollup row separate from retained detail", () => {
    const catalog = [] as Parameters<typeof groupRows>[0];
    const current = billingUsageRowSchema.parse({ service_slug: "svc", metric: "requests", lago_metric_code: "m", layer: "platform", quantity: 1, requests: 1, bytes: 0, events: 1, lago_acked: true, detail_retained: true });
    const older = billingUsageRowSchema.parse({ ...current, detail_retained: false, lago_acked: false, quantity: 9, events: 9 });
    const groups = groupRows(catalog, [current, older], "service");
    expect(groups).toHaveLength(2);
    expect(groups.map((group) => group.name).some((name) => name.includes("Older than 30 days"))).toBe(true);
    expect(usageStatus([older]).label).toBe("Unavailable");
    expect(groupRows(catalog, [older], "operation")[0]!.name).toBe("svc · Older than 30 days");
    expect(groupRows(catalog, [older], "agent")[0]!.name).toBe("Unavailable · Older than 30 days");
  });
});

describe.each([
  ["zh-CN", "未记录模型", "未记录智能体密钥", "基础价格"],
  ["zh-TW", "未記錄模型", "未記錄代理程式金鑰", "基礎價格"],
])("usage group labels in %s", (language, model, agent, basePrice) => {
  afterEach(async () => { await appI18n.changeLanguage("en"); });

  it("localizes missing model and agent labels while preserving recorded names", async () => {
    await appI18n.changeLanguage(language);
    const rows = [billingRow(), billingRow({ model: "Active", api_key_id: "key", api_key_name: "Expired" })];
    expect(groupRows([], rows, "model").map(group => group.name)).toEqual(expect.arrayContaining([model, "Active"]));
    expect(groupRows([], rows, "agent").map(group => group.name)).toEqual(expect.arrayContaining([agent, "Expired"]));
  });

  it("localizes the base price on operation groups while preserving named operations", async () => {
    await appI18n.changeLanguage(language);
    const rows = [billingRow(), billingRow({ operation: "Active" })];
    expect(groupRows([], rows, "operation").map(group => group.name)).toEqual(
      expect.arrayContaining([`example llm · ${basePrice}`, "example llm · Active"]),
    );
  });
});

describe("service identity across slugs", () => {
  const catalog = [{ slug: "llm-one", name: "LLM One", inference: null }];
  const catalogRow = billingUsageRowSchema.parse(billingRow({ service_id: "svc-1", service_slug: "llm-one" }));
  const connectionRow = billingUsageRowSchema.parse(billingRow({ service_id: "svc-1", service_slug: "a-connection" }));

  it("names a service after the slug the catalog knows, whichever row comes first", () => {
    for (const rows of [[connectionRow, catalogRow], [catalogRow, connectionRow]]) {
      const groups = groupRows(catalog, rows, "service");
      expect(groups.map((group) => [group.key, group.name, group.slug, group.rows.length])).toEqual([
        ["svc-1", "LLM One", "llm-one", 2],
      ]);
    }
  });

  it("chooses the same slug for every row of a service the catalog does not list", () => {
    const other = billingUsageRowSchema.parse(billingRow({ service_id: "svc-2", service_slug: "zeta" }));
    const alias = billingUsageRowSchema.parse(billingRow({ service_id: "svc-2", service_slug: "alpha" }));
    const slugOf = serviceSlugResolver([], [other, alias]);
    expect([slugOf(other), slugOf(alias)]).toEqual(["alpha", "alpha"]);
  });
});
