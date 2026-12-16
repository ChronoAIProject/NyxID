import * as challengeUiState from "../features/activity/challengeUiState";
import { translationTestMocks } from "../i18n/translationTestHarness";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { URL, fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import test from "node:test";
import ts from "typescript";
import type { ChallengeDetail } from "../lib/api/types";

type Element = { type: string; props: Record<string, any> };

// Exercise the real card source; replace only native rendering and theme.
function loadCard(
  name: "HistoryCard" | "ChallengeCard",
  openedUrls: string[] = [],
  getFrontendUrl = () => "https://app.example.test",
  dimensions = { width: 390, height: 844, fontScale: 1 },
) {
  const filename = fileURLToPath(new URL(`./${name}.tsx`, import.meta.url));
  const output = ts.transpileModule(readFileSync(filename, "utf8"), {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2022,
      jsx: ts.JsxEmit.ReactJSX,
      esModuleInterop: true,
    },
  }).outputText;
  const mocks: Record<string, unknown> = {
    ...translationTestMocks,
    "../features/activity/challengeUiState":challengeUiState,
    react: { useMemo: (create: () => unknown) => create() },
    "react/jsx-runtime": {
      jsx: (type: string, props: unknown) => ({ type, props }),
      jsxs: (type: string, props: unknown) => ({ type, props }),
    },
    "./ServiceIcon": { ServiceIcon: "ServiceIcon" },
    // Live text-size changes re-measure card text (DynamicTypeText).
    "./DynamicTypeText": { DynamicTypeText: "Text" },
    "./GroupedCell": { GroupedCell: "GroupedCell" },
    "./settings/SettingsList": { SettingsRow: "SettingsRow" },
    "./workspace/workspaceFloatingInset": { useFloatingTrailingInset: () => 0 },
    "../lib/env": { getFrontendUrl },
    "lucide-react-native": { ChevronRight: "ChevronRight" },
    "react-native": {
      Linking: { openURL: async (url: string) => { openedUrls.push(url); } },
      useWindowDimensions: () => dimensions,
      Pressable: "Pressable",
      Text: "Text",
      View: "View",
      StyleSheet: { create: (styles: unknown) => styles },
    },
    "../theme/designTokens": {
      TOUCH_TARGET: 44,
      spacing: {},
      typeScale: {},
    },
    "../theme/ThemeContext": {
      useTheme: () => ({
        colors: {
          riskHigh: { text: "high" },
          riskMedium: { text: "medium" },
          riskLow: { text: "low" },
        },
        mode: "light",
      }),
    },
  };
  const exports: Record<string, (props: any) => Element> = {};
  runInNewContext(
    output,
    {
      exports,
      require: (dependency: string) => {
        assert.ok(dependency in mocks, `Unexpected import: ${dependency}`);
        return mocks[dependency];
      },
      Date,
    },
    { filename },
  );
  assert.ok(exports[name]);
  return exports[name];
}

/** Walk the tree, rendering local components such as the decision pair. */
function elements(root: Element): Element[] {
  const node = root as unknown as { type: unknown; props: any };
  if (typeof node.type === "function")
    return [root, ...elements((node.type as (p: any) => Element)(node.props))];
  return [
    root,
    ...[root.props.children]
      .flat(Infinity)
      .flatMap((child) =>
        child && typeof child === "object" && "props" in child
          ? elements(child)
          : [],
      ),
  ];
}
function textContent(root: Element): string {
  const node = root as unknown as { type: unknown; props: any };
  if (typeof node.type === "function")
    return textContent((node.type as (p: any) => Element)(node.props));
  return [root.props.children]
    .flat(Infinity)
    .map((child) =>
      child && typeof child === "object" && "props" in child
        ? textContent(child)
        : typeof child === "string" || typeof child === "number"
          ? String(child)
          : "",
    )
    .join("");
}
/** The row that opens the request detail (the cell's first pressable). */
function opener(root: Element): Element {
  const found = elements(root).find(
    (e) => e.type === "Pressable" && "accessibilityHint" in e.props,
  );
  assert.ok(found);
  return found;
}
function displayTime(value: string): string {
  return new Date(value).toLocaleString("en-US", {
    month: "short",
    day: "numeric",
    year: "numeric",
    hour: "numeric",
    minute: "2-digit",
  });
}
const request: ChallengeDetail = {
  id: "approval-request",
  title: "Cloudflare",
  service_slug: "cloudflare",
  action: "POST",
  resource: "/zones/zone-id/dns_records",
  summary:
    "Create a DNS record in the production zone for api.example.com, pointing to 192.0.2.1 with proxying enabled.",
  request_context: { client: "agent", requester: "AuricBot · nyx_key_abcd" },
  status: "PENDING",
  approval_mode: "per_request",
  risk_level: "unknown",
  created_at: "2026-10-12T10:00:00Z",
  expires_at: "2099-01-01T00:00:00Z",
};
const HistoryCard = loadCard("HistoryCard");
const ChallengeCard = loadCard("ChallengeCard");

test("execution proposals keep the grouped card and only offer web review", () => {
  const openedUrls: string[] = [];
  let frontendUrl = "https://app.example.test";
  const Card = loadCard("ChallengeCard", openedUrls, () => frontendUrl);
  const tree = Card({
    challenge: {
      ...request,
      execution_proposal: {
        version: 1, supported: true, can_decide: true,
        state: "pending", review_path: "/assistant/approvals",
      },
    },
    onApprove: () => assert.fail("Execution proposal approved from mobile"),
    onDeny: () => assert.fail("Execution proposal denied from mobile"),
  });
  assert.equal(tree.type, "GroupedCell");
  assert.match(textContent(tree), /Review the exact scope and duration in the web app/);
  assert.doesNotMatch(textContent(tree), /Approval applies only|Approving allows/);
  assert.ok(elements(tree).every((e) =>
    (e.type as unknown as { name?: string }).name !== "ApprovalDecisionPair"));
  const link = elements(tree).find((e) => e.type === "SettingsRow" && e.props.label === "Review in the web app");
  assert.ok(link);
  assert.equal(link.props.tone, "action");
  assert.equal(link.props.accessibilityRole, "link");
  link.props.onPress();
  assert.deepEqual(openedUrls, ["https://app.example.test/assistant/approvals"]);
  frontendUrl = "https://selected.example.test";
  link.props.onPress();
  assert.deepEqual(openedUrls, [
    "https://app.example.test/assistant/approvals",
    "https://selected.example.test/assistant/approvals",
  ]);
});

test("pending card shows the complete operation, requester and service, and opens its detail", () => {
  let opened = 0;
  const tree = ChallengeCard({
    challenge: { ...request, from_org_policy: true, org_name: "Chrono" },
    onPress: () => opened++,
  });
  const summary = elements(tree).find(
    (e) => e.type === "Text" && textContent(e) === request.summary,
  );
  assert.ok(summary);
  assert.equal(summary.props.numberOfLines, undefined);
  assert.ok(textContent(tree).indexOf("Cloudflare") < textContent(tree).indexOf(request.summary));
  assert.match(textContent(tree), /Cloudflare/);
  assert.match(textContent(tree), /Requested by AuricBot · nyx_key_abcd/);
  assert.match(textContent(tree), /Org · Chrono · Per-request/);
  assert.doesNotMatch(textContent(tree), /risk/);
  assert.equal(tree.type, "GroupedCell");
  assert.equal(opener(tree).props.accessibilityRole, "button");
  assert.match(opener(tree).props.accessibilityHint, /details/);
  opener(tree).props.onPress();
  assert.equal(opened, 1);
});

test("pending card retains decision callbacks and known risk/grant evidence", () => {
  let approved = 0,
    denied = 0;
  const tree = ChallengeCard({
    challenge: { ...request, risk_level: "high", approval_mode: "grant" },
    grantDurationLabel: "7 days",
    onApprove: () => approved++,
    onDeny: () => denied++,
  });
  assert.match(textContent(tree), /High risk · Grant mode/);
  assert.match(
    textContent(tree),
    /Approving allows matching requests for 7 days/,
  );
  for (const label of ["Approve", "Deny"]) {
    const button = elements(tree).find(
      (e) => e.type === "Pressable" && textContent(e) === label,
    );
    assert.ok(button);
    assert.equal(button.props.disabled, false);
    button.props.onPress();
  }
  assert.equal(approved, 1);
  assert.equal(denied, 1);
});

test("pending decisions remain blocked for unknown/elapsed expiry, settled status and mutation", () => {
  for (const [challenge, isMutating] of [
    [{ ...request, expires_at: "" }, false],
    [{ ...request, expires_at: "2020-01-01T00:00:00Z" }, false],
    [{ ...request, status: "APPROVED" }, false],
    [request, true],
  ] as const) {
    const tree = ChallengeCard({ challenge, isMutating });
    const buttons = elements(tree).filter(
      (e) =>
        e.type === "Pressable" && ["Approve", "Deny"].includes(textContent(e)),
    );
    assert.equal(buttons.length, 2);
    assert.ok(buttons.every((button) => button.props.disabled));
  }
});

test("history shows actual decision channel and decision time without attributing it to the reader", () => {
  for (const [decision_channel, label] of [
    ["web", "Web"],
    ["telegram", "Telegram"],
    ["mobile", "Mobile"],
    ["push", "Mobile"],
  ]) {
    const decided_at = "2026-10-14T15:30:00Z";
    const tree = HistoryCard({
      item: { ...request, status: "APPROVED", decided_at, decision_channel },
    });
    const text = textContent(tree);
    assert.ok(text.includes(request.summary));
    assert.ok(text.indexOf("Cloudflare") < text.indexOf(request.summary));
    assert.ok(text.includes(`via ${label}`));
    assert.ok(text.includes(`Decided ${displayTime(decided_at)}`));
    assert.ok(text.includes("Requested by AuricBot · nyx_key_abcd"));
    assert.ok(!text.includes("You approved"));
    assert.ok(!text.includes(displayTime(request.created_at)));
    assert.match(textContent(tree), /Approved/);
    assert.doesNotMatch(textContent(tree), /risk/);
    assert.equal(
      elements(tree).find(
        (e) => e.type === "Text" && textContent(e) === request.summary,
      )?.props.numberOfLines,
      undefined,
    );
  }
});

test("history falls back to request time without inventing a decision timestamp or channel", () => {
  for (const decided_at of [undefined, null, "invalid"]) {
    const tree = HistoryCard({
      item: { ...request, status: "DENIED", decided_at },
    });
    assert.match(textContent(tree), /Requested/);
    assert.ok(textContent(tree).includes(displayTime(request.created_at)));
    assert.doesNotMatch(textContent(tree), /Decided|via |You denied/);
    assert.match(textContent(tree), /Denied/);
  }
});

test("history preserves detail navigation and known risk without truncating the request", () => {
  let opened = 0;
  const tree = HistoryCard({
    item: { ...request, status: "EXPIRED", risk_level: "medium" },
    onPress: () => opened++,
  });
  opener(tree).props.onPress();
  assert.equal(opened, 1);
  assert.match(textContent(tree), /Medium risk/);
  assert.match(opener(tree).props.accessibilityLabel, /^Expired: /);
  assert.ok(textContent(tree).includes(request.summary));
});

test("the request expiry and one-request scope are visible before deciding", () => {
  const expires_at = new Date(Date.now() + 180_000).toISOString();
  const single = ChallengeCard({ challenge: { ...request, expires_at } });
  assert.match(textContent(single), /Expires in 3 min/);
  assert.match(textContent(single), /Approval applies only to this request/);
  const invalid = ChallengeCard({ challenge: { ...request, expires_at: "" } });
  assert.match(textContent(invalid), /Expiry unavailable/);
});

test("offline decisions are disabled while cached request details remain readable", () => {
  const tree = ChallengeCard({
    challenge: request,
    decisionsDisabled: true,
    onPress: () => {},
  });
  assert.equal(opener(tree).props.disabled, false);
  const decisions = elements(tree).filter(
    (e) =>
      e.type === "Pressable" && ["Approve", "Deny"].includes(textContent(e)),
  );
  assert.equal(decisions.length, 2);
  assert.ok(decisions.every((button) => button.props.disabled));
});

test("pending rows place Approve and Deny in one borderless split row below the request", () => {
  const tree = ChallengeCard({ challenge: request, onPress: () => {} });
  const all = elements(tree);
  const pair = all.find(
    (e) => (e.type as unknown as { name?: string }).name === "ApprovalDecisionPair",
  );
  assert.ok(pair);
  assert.equal(pair.props.divider, undefined);
  const decisions = all.filter(
    (e) =>
      e.type === "Pressable" && ["Approve", "Deny"].includes(textContent(e)),
  );
  assert.deepEqual(
    decisions.map((e) => textContent(e)),
    ["Approve", "Deny"],
  );
  assert.ok(all.every((e) => e.type !== "StatusBadge"));
});

test("approval and activity cards retain base native paragraph identity", () => {
  for (const name of ["HistoryCard", "ChallengeCard", "GrantCard"]) {
    const source = readFileSync(new URL(`./${name}.tsx`, import.meta.url), "utf8");
    assert.doesNotMatch(source, /DynamicTypeText as Text/, name);
    assert.match(source, /import \{[^}]*\bText\b[^}]*\} from "react-native"/, name);
    assert.doesNotMatch(source, /[^a-zA-Z]height: \d/, `${name}: no fixed row height`);
  }
});

test("the pending card displays its frozen policy duration instead of the account duration", () => {
  const tree=ChallengeCard({challenge:{...request,approval_mode:"grant",grant_expiry_days:2},grantDurationLabel:"7 days"});
  const text=textContent(tree);assert.ok(text.includes("2 days"));assert.ok(!text.includes("7 days"));
});

test("large-text history keeps its outcome inside the wide body below the summary", () => {
  const C = loadCard("HistoryCard", [], undefined, { width: 390, height: 844, fontScale: 2 });
  const tree = C({ item: { ...request, status: "EXPIRED" } });
  const body = elements(tree).find(n => n.type === "View" && n.props.style?.flex === 1)!;
  assert.ok(textContent(body).includes("Expired"));
  const title = elements(body).find(n => n.props.children === request.title)!;
  assert.equal(title.props.numberOfLines, undefined);
});


test("owner-chat mobile queue keeps evidence without decisions or a web-review action", () => {
  for (const [status, expires_at, live] of [["PENDING", "2099-01-01", true], ["PENDING", "2000-01-01", false], ["APPROVED", "2099-01-01", false], ["DENIED", "2099-01-01", false], ["EXPIRED", "2099-01-01", false]] as const) {
    const tree = ChallengeCard({challenge: {...request, status, expires_at, decision_destination: "originating_owner_chat"},
      onApprove: () => assert.fail("owner-chat approval from mobile"), onDeny: () => assert.fail("owner-chat denial from mobile")});
    assert.equal(textContent(tree).includes("Review this request in your original private chat with NyxBot."), live);
    assert.ok(textContent(tree).includes(request.summary));
    assert.ok(elements(tree).every(e => e.props.accessibilityRole !== "link" && e.props.accessibilityLabel !== "Approve" && e.props.accessibilityLabel !== "Deny"));
    assert.ok(elements(tree).every(e => (e.type as unknown as {name?: string}).name !== "ApprovalDecisionPair"));
  }
});
