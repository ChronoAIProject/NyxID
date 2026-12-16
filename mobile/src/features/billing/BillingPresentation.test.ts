import assert from "node:assert/strict";
import { URL, fileURLToPath } from "node:url";
import test from "node:test";
import { hookHarness } from "../assistant/assistantHookTestHarness";
import * as credits from "./credits";
import * as summary from "./balanceSummary";
import { allowancesSchema, grantsSchema, serviceUsage, usageSchema, walletSchema } from "./billingContracts";
import { allowanceFixture, grantFixture, usageFixture, walletFixture } from "./billingFixtures";
import { setAppTranslationLanguage } from "../../i18n/appTranslation";

type Element = { type: unknown; props: Record<string, any> };
function elements(root: Element): Element[] {
  return [root, ...[root.props.children].flat(Infinity).flatMap((child) => child && typeof child === "object" && "props" in child ? elements(child) : [])];
}
const text = (root: Element) => elements(root).flatMap((element) => [element.props.children].flat(Infinity)).filter((value) => typeof value === "string").join(" ");

function setup(component: string, props: Record<string, unknown>) {
  const jsx = (type: unknown, props: Record<string, unknown>): Element => typeof type === "function" ? type(props) : { type, props };
  const harness = hookHarness<Element>({
    "react/jsx-runtime": { jsx, jsxs: jsx, Fragment: "Fragment" },
    // Rows keep their props so tests read label, value and spoken label directly.
    "../../components/settings/SettingsList": {
      SettingsGroup: (props: Record<string, unknown>) => ({ type: "SettingsGroup", props }),
      SettingsRow: (props: Record<string, unknown>) => ({ type: "SettingsRow", props }),
    },
    "./credits": credits,
    "./balanceSummary": summary,
  });
  const components = harness.load(fileURLToPath(new URL("./BillingPresentation.tsx", import.meta.url))) as Record<string, (props: Record<string, unknown>) => Element>;
  harness.mount(() => components[component]!(props));
  return { harness, all: () => elements(harness.value()), text: () => text(harness.value()) };
}

const rows = (screen: ReturnType<typeof setup>) => screen.all().filter((item) => item.type === "SettingsRow").map((item) => item.props);

test("the balance group shows rounded values, speaks exact amounts and marks negatives red", (t) => {
  const screen = setup("BillingWalletCard", { wallet: walletSchema.parse(walletFixture), grants: [], allowances: [], now: Date.now() });
  t.after(screen.harness.unmount);
  const group = screen.all().find((item) => item.type === "SettingsGroup")!;
  assert.equal(group.props.title, "Balance");
  const available = rows(screen).find((row) => row.label === "Available credits")!;
  assert.equal(available.value, "-1.334568 credits", "visible balance rounds to six decimals");
  assert.equal(available.accessibilityLabel, "Available credits: -1.334567890126", "VoiceOver keeps exact credits");
  assert.equal(available.valueTone, "danger");
  const spoken = rows(screen).map((row) => row.accessibilityLabel);
  assert.ok(spoken.includes("Credit limit: 100 credits"));
  assert.ok(spoken.includes("Pending / reserved: 0.100000000002 credits"));
  assert.ok(spoken.includes("Pending expiry: 1.234567890123 credits"));
  assert.doesNotMatch(screen.text(), /Personal wallet|Updated|Available with overdraft|Active/);
});

test("grants stay in Balance while allowances group under their service with one row per metric", (t) => {
  const screen = setup("BillingWalletCard", {
    wallet: walletSchema.parse(walletFixture), now: Date.parse("2026-10-28T00:00:00Z"),
    grants: grantsSchema.parse({ grants: [{ ...grantFixture, remaining: "10.000000000002", held: "0.000000000001" }] }).grants,
    allowances: allowancesSchema.parse({ allowances: [allowanceFixture] }).allowances,
  });
  t.after(screen.harness.unmount);
  const titles = screen.all().filter((item) => item.type === "SettingsGroup").map((item) => item.props.title);
  assert.deepEqual(titles, ["Balance", "Included · example · This month"]);
  assert.ok(rows(screen).some((row) => /Included credits · example · service limits apply/.test(row.label)));
  assert.ok(rows(screen).some((row) => /^Expiring .*2026/.test(row.label)));
  assert.deepEqual(
    JSON.parse(JSON.stringify(rows(screen).find((row) => row.label === "Requests"))),
    { label: "Requests", value: "690 of 1,000 left" },
  );
  assert.doesNotMatch(screen.text(), /Development credits|Granted|Consumed/);
});

test("per-service history is one row per service with an exact spoken amount", (t) => {
  const screen = setup("BillingServiceCard", { service: serviceUsage(usageSchema.parse(usageFixture).rows)[0] });
  t.after(screen.harness.unmount);
  const [row] = rows(screen);
  assert.equal(row!.label, "example");
  assert.equal(row!.value, "9,007,199,254,740,993 credits");
  assert.equal(row!.accessibilityLabel, "example: 9,007,199,254,740,993.000000000003 credits");
});

test("usage history is a disclosure row that reports its expansion state", (t) => {
  let presses = 0;
  const screen = setup("BillingHistoryRow", { expanded: false, onPress: () => { presses++; } });
  t.after(screen.harness.unmount);
  const [row] = rows(screen);
  assert.equal(row!.label, "Usage history");
  assert.equal(row!.accessibilityState.expanded, false);
  assert.equal(row!.value, undefined);
  row!.onPress();
  assert.equal(presses, 1);
});

test("expanded usage translates billing layers and unknown values in both Chinese locales", (t) => {
  t.after(() => setAppTranslationLanguage("en"));
  const service = serviceUsage(usageSchema.parse(usageFixture).rows)[0]!;
  const screen = setup("BillingServiceCard", { service: {
    ...service,
    rows: ["platform", "resale", "future_layer"].map((layer) => ({ ...service.rows[0]!, layer })),
  } });
  t.after(screen.harness.unmount);
  rows(screen)[0]!.onPress();
  screen.harness.flush();
  for (const [language, names] of [
    ["en", ["Platform", "Resale", "Other billing layer"]],
    ["zh-CN", ["平台", "转售", "其他计费层"]],
    ["zh-TW", ["平台", "轉售", "其他計費層"]],
  ] as const) {
    setAppTranslationLanguage(language);
    screen.harness.render();
    assert.deepEqual(rows(screen).slice(1).map((row) => row.detail.split(" · ")[0]), names);
  }
});

test("allowance metric rows follow Chinese language changes without translating service identities", (t) => {
  t.after(() => setAppTranslationLanguage("en"));
  const metrics = ["input_tokens", "cache_write_tokens", "output_tokens", "cache_read_tokens", "images"];
  const screen = setup("BillingWalletCard", {
    wallet: walletSchema.parse(walletFixture),
    grants: [],
    now: Date.parse("2026-10-28T00:00:00Z"),
    allowances: allowancesSchema.parse({ allowances: metrics.map((metric) => ({
      ...allowanceFixture,
      allowance: { ...allowanceFixture.allowance, id: metric, service_slug: "OpenAI GPT-4o", metric },
    })) }).allowances,
  });
  t.after(screen.harness.unmount);
  for (const [language, names] of [
    ["zh-CN", ["输入词元", "缓存写入词元", "输出词元", "缓存读取词元", "图像"]],
    ["zh-TW", ["輸入詞元", "快取寫入詞元", "輸出詞元", "快取讀取詞元", "影像"]],
  ] as const) {
    setAppTranslationLanguage(language);
    screen.harness.render();
    const expectedNames = new Set<string>(names);
    const metricRows = rows(screen).filter((row) => expectedNames.has(row.label));
    assert.deepEqual(metricRows.map((row) => row.label), [...names]);
    assert.ok(metricRows.every((row) => row.value === "剩余 690 / 1,000" || row.value === "剩餘 690 / 1,000"));
    const groups = screen.all().filter((row) => row.type === "SettingsGroup");
    assert.ok(groups.some((group) => group.props.title.includes("OpenAI GPT-4o")));
    assert.ok(groups.some((group) => group.props.title.includes("本月")));
    assert.ok(!metricRows.some((row) => /tokens|Images/i.test(row.label)));
  }
});

test("included and expiring balances use the selected credit unit and announce exact amounts", (t) => {
  t.after(() => setAppTranslationLanguage("en"));
  const screen = setup("BillingWalletCard", {
    wallet: walletSchema.parse(walletFixture), now: Date.parse("2026-10-28T00:00:00Z"),
    grants: grantsSchema.parse({ grants: [{ ...grantFixture, remaining: "1000.000000000002",
      held: "0", scope: { all_services: true, service_ids: [], service_slugs: [] }, service_limits: [] }] }).grants,
    allowances: [],
  });
  t.after(screen.harness.unmount);
  for (const [language, unit] of [["zh-CN", "积分"], ["zh-TW", "積分"]] as const) {
    setAppTranslationLanguage(language);
    screen.harness.render();
    const funded = rows(screen).filter(row => row.value === "1,000 " + unit);
    assert.equal(funded.length, 2);
    assert.ok(funded.every(row => row.accessibilityLabel.includes("1000.000000000002 " + unit)));
  }
});

test("missing wallet retains exact granted credits and free allowance units without a numeric wallet balance", (t) => {
  const screen = setup("BillingWalletCard", {
    wallet: null, now: Date.parse("2026-10-28T00:00:00Z"),
    grants: grantsSchema.parse({ grants: [{ ...grantFixture, remaining: "10", held: "0", service_limits: [] }] }).grants,
    allowances: allowancesSchema.parse({ allowances: [allowanceFixture] }).allowances,
  });
  t.after(screen.harness.unmount);
  const visible = rows(screen);
  assert.equal(visible.some((row) => row.label === "Available credits"), false);
  assert.ok(visible.some((row) => row.accessibilityLabel === "Included credits · example: 10 credits"));
  assert.ok(visible.some((row) => row.label === "Requests" && row.value === "690 of 1,000 left"));
});
