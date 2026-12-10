import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { deferred, hookHarness } from "../assistant/assistantHookTestHarness";
import * as codes from "./deviceUserCode";
import { createStagingPublicPreviewApi } from "../../lib/api/stagingPublicPreviewApi";

const path = (name: string) => fileURLToPath(new URL(name, import.meta.url));
const orgId = "52aa284c-b5b2-49bd-9d12-79f24772dbd7";
const pending = { status: "pending", seconds_remaining: 60, initiated_at: "2026-12-10T00:00:00Z", expires_at: "2026-12-10T00:01:00Z" };
const profile = { id: "production-person", is_active: true, email_verified: true, user_type: "person", capabilities: { enabled_features: ["auth:staging-qr-login"] } };
function setup() {
  let generation = 0;
  let platform = "ios";
  let apiOrigin = "https://api.nyxid.ai/api/v1";
  let me: () => Promise<unknown> = async () => profile;
  let orgs: () => Promise<unknown> = async () => ({ orgs: [{ id: orgId }] });
  const calls: string[] = [];
  const launches: unknown[][] = [];
  let dismissed = 0;
  let eligibility = "eligible";
  let production: (kind: string) => Promise<unknown> = async (kind) => { throw { errorCode: kind === "device" ? 11207 : 11907, statusCode: 400 }; };
  let stage: (kind: string) => Promise<unknown> = async () => pending;
  let browser: () => Promise<unknown> = async () => ({ type: "dismiss" });
  const harness = hookHarness({
    "react-native": { Platform: { get OS() { return platform; } } },
    "../../lib/api/mobileApi": { mobileApi: {
      getAccountProfile: async () => { calls.push("profile"); return me(); },
      getOrganizations: async (account: string) => { assert.equal(account, profile.id); calls.push("orgs"); return orgs(); },
      previewAuthDevice: async () => { calls.push("prod:device"); return production("device"); },
    } },
    "../../lib/api/agentKeyLoginApi": { agentKeyLoginApi: { preview: async () => { calls.push("prod:agent-key"); return production("agent-key"); } } },
    "../../lib/api/baseUrl": { getApiBaseUrl: () => apiOrigin },
    "../../lib/auth/sessionStore": { authSessionGeneration: () => generation },
    "./deviceUserCode": codes,
    "../../lib/api/stagingPublicPreviewApi": { previewStagingRequest: async (_code: string, kind: string) => { calls.push(`stage:${kind}`); return { ...await stage(kind) as object, staging: kind }; } },
    "expo-web-browser": {
      openAuthSessionAsync: (...args: unknown[]) => { launches.push(args); return browser(); },
      dismissAuthSession: () => { dismissed++; },
    },
  }, { Date });
  const gate = harness.load(path("./stagingQr.ts")) as typeof import("./stagingQr");
  harness.mock("./stagingQr", { checkStagingQrEligibility: async () => { calls.push("gate"); return eligibility; } });
  harness.mock("./loginRequestErrors", harness.load(path("./loginRequestErrors.ts")));
  const resolver = harness.load(path("./loginRequestResolver.ts")) as typeof import("./loginRequestResolver");
  return { gate, resolver, calls, launches, dismissed: () => dismissed,
    session: () => { generation++; }, platform: (value: string) => { platform = value; },
    origin: (value: string) => { apiOrigin = value; },
    me: (value: typeof me) => { me = value; }, orgs: (value: typeof orgs) => { orgs = value; },
    production: (value: typeof production) => { production = value; },
    stage: (value: typeof stage) => { stage = value; }, eligibility: (value: string) => { eligibility = value; },
    browser: (value: typeof browser) => { browser = value; },
  };
}

test("staging gate requires a fresh enabled active person and immutable active ChronoAI membership", async () => {
  const env = setup();
  assert.equal(await env.gate.checkStagingQrEligibility(), "eligible");
  assert.deepEqual(env.calls, ["profile", "orgs"]);
  for (const orgs of [{ orgs: [] }, { orgs: [{ id: "outsider", slug: "chronoai" }] }]) {
    env.orgs(async () => orgs);
    assert.equal(await env.gate.checkStagingQrEligibility(), "ineligible");
  }
  for (const bad of [{ ...profile, user_type: undefined }, { ...profile, is_active: false }, { ...profile, email_verified: false }, { ...profile, user_type: "org" }, { ...profile, capabilities: { enabled_features: [] } }]) {
    env.calls.length = 0; env.me(async () => bad);
    assert.equal(await env.gate.checkStagingQrEligibility(), "ineligible");
    assert.deepEqual(env.calls, ["profile"]);
  }
});

test("gate refuses non-iOS/non-production primary sessions and fails closed on errors, malformed membership or session replacement", async () => {
  const env = setup(); env.platform("android");
  assert.equal(await env.gate.checkStagingQrEligibility(), "ineligible"); assert.deepEqual(env.calls, []);
  env.platform("ios"); env.origin("https://staging-api.nyxid.ai/api/v1");
  assert.equal(await env.gate.checkStagingQrEligibility(), "ineligible"); assert.deepEqual(env.calls, []);
  env.origin("https://api.nyxid.ai/api/v1");
  for (const value of [null, { orgs: [{ slug: "chronoai" }] }]) {
    env.orgs(async () => value); assert.equal(await env.gate.checkStagingQrEligibility(), "unavailable");
  }
  env.orgs(async () => { throw { statusCode: 401 }; });
  assert.equal(await env.gate.checkStagingQrEligibility(), "unavailable");
  env.me(async () => { env.session(); return profile; });
  assert.equal(await env.gate.checkStagingQrEligibility(), "unavailable");
});

for (const kind of ["device", "agent-key"] as const) {
  test(`explicit ${kind} staging QR cannot resolve a colliding production request`, async () => {
    const env = setup(); env.production(async () => pending);
    const result = await env.resolver.resolveLoginRequest("ABCD-EFGH", kind, undefined, "staging");
    assert.equal(result.environment, "staging"); assert.equal(result.kind, kind);
    assert.deepEqual(env.calls, ["gate", `stage:${kind}`]);
    const release = env.resolver.handoffLoginRequest("ABCDEFGH", result);
    assert.equal(env.resolver.takeLoginRequest("ABCDEFGH", kind, "production"), null);
    assert.equal(env.resolver.takeLoginRequest("ABCDEFGH", kind, "staging")?.result.environment, "staging"); release();
  });
  test(`explicit production ${kind} QR never falls back`, async () => {
    const env = setup();
    await assert.rejects(env.resolver.resolveLoginRequest("ABCDEFGH", kind, undefined, "production"), { kind: "not_found" });
    assert.ok(env.calls.every((value) => value.startsWith("prod:")));
  });
}

test("unpinned lookup checks both production kinds before gated staging, and never checks membership for a production hit", async () => {
  const env = setup();
  assert.equal((await env.resolver.resolveLoginRequest("ABCDEFGH", "device")).environment, "staging");
  assert.deepEqual(env.calls, ["prod:device", "prod:agent-key", "gate", "stage:device"]);
  env.calls.length = 0; env.production(async () => pending);
  assert.equal((await env.resolver.resolveLoginRequest("ABCDEFGH", "device")).environment, "production");
  assert.deepEqual(env.calls, ["prod:device"]);
});

for (const failure of [{ statusCode: 401 }, { statusCode: 403, errorCode: 11207 }, { statusCode: 429, errorCode: 11207 }, { statusCode: 500, errorCode: 11207 }, { statusCode: 0 }, { errorKey: "invalid_error_response" }]) {
  test(`production failure ${JSON.stringify(failure)} never falls back to staging`, async () => {
    const env = setup(); env.production(async () => { throw failure; });
    await assert.rejects(env.resolver.resolveLoginRequest("ABCDEFGH", "device"));
    assert.deepEqual(env.calls, ["prod:device"]);
  });
}

test("outsider/unavailable gate makes zero staging requests and does not change production not-found", async () => {
  for (const eligibility of ["ineligible", "unavailable"]) {
    const env = setup(); env.eligibility(eligibility);
    await assert.rejects(env.resolver.resolveLoginRequest("ABCDEFGH", "device"), { kind: "not_found" });
    assert.deepEqual(env.calls, ["prod:device", "prod:agent-key", "gate"]);
    env.calls.length = 0;
    await assert.rejects(env.resolver.resolveLoginRequest("ABCDEFGH", "device", undefined, "staging"));
    assert.deepEqual(env.calls, ["gate"]);
  }
});

for (const type of ["cancel", "dismiss", "success"]) {
  test(`isolated staging browser ${type} returns no approval and uses the reconstructed fixed URL`, async () => {
    const env = setup(); env.browser(async () => ({ type, url: "nyxid://evil" }));
    assert.equal(await env.gate.openStagingBrowser("ABCD-EFGH", "agent-key", () => {}), undefined);
    assert.deepEqual(JSON.parse(JSON.stringify(env.launches)), [["https://staging.nyxid.ai/login/agent-key?user_code=ABCD-EFGH", null, { preferEphemeralSession: true }]]);
    assert.throws(() => env.gate.stagingApprovalUrl("https://evil.test", "device"));
  });
}

test("browser double-open lock, launch failure and cancellation all retain lifecycle fences", async () => {
  const env = setup(); const pendingBrowser = deferred<unknown>();
  env.browser(() => pendingBrowser.promise);
  let valid = true; const guard = () => { if (!valid) throw new Error("changed"); };
  const opened = env.gate.openStagingBrowser("ABCDEFGH", "device", guard);
  await new Promise((resolve) => setImmediate(resolve));
  await assert.rejects(env.gate.openStagingBrowser("ABCDEFGH", "device", guard), /busy/);
  valid = false; env.gate.dismissStagingBrowser(); pendingBrowser.resolve({ type: "dismiss" });
  await assert.rejects(opened, /changed/); assert.equal(env.dismissed(), 1);
  env.browser(async () => { throw new Error("native launch refused"); });
  await assert.rejects(env.gate.openStagingBrowser("ABCDEFGH", "device", () => {}), /native launch refused/);
  env.browser(async () => ({ type: "cancel" }));
  await env.gate.openStagingBrowser("ABCDEFGH", "device", () => {});
});

test("public staging transport is fixed-origin, bounded, unauthenticated and redirect-refusing for both kinds", async () => {
  const calls: [unknown, RequestInit | undefined][] = [];
  const api = createStagingPublicPreviewApi(async (url, options) => {
    calls.push([url, options]);
    return Response.json({ ...pending, requested_profile: null, interval: 5, stagingBinding: { fake: true } });
  });
  for (const kind of ["device", "agent-key"] as const) {
    const result = await api("ABCD-EFGH", kind);
    assert.equal(result.staging, kind); assert.equal(result.supports_grant_choice, false);
    assert.equal("stagingBinding" in result, false);
    const [url, options] = calls.at(-1)!;
    assert.equal(url, `https://staging-api.nyxid.ai/api/v1/auth/${kind}/preview`);
    assert.equal(options?.credentials, "omit"); assert.equal(options?.redirect, "error");
    assert.deepEqual(options?.headers, { Accept: "application/json", "Content-Type": "application/json" });
    assert.equal(options?.body, '{"user_code":"ABCDEFGH"}');
    assert.ok(options?.signal);
  }
  await assert.rejects(api("bad", "device")); assert.equal(calls.length, 2);
  for (const response of [Response.json({}, { status: 401 }), Response.json({ status: "bogus" }), new Response("x".repeat(16 * 1024 + 1))]) {
    await assert.rejects(createStagingPublicPreviewApi(async () => response)("ABCDEFGH", "device"));
  }
});

test("staging rate limit has an independent cooldown that leaves production resolution usable", async (t) => {
  let now = Date.now(); t.mock.method(Date, "now", () => now);
  let requests = 0;
  const api = createStagingPublicPreviewApi(async () => { requests++; return Response.json({ error: "rate_limited", error_code: 11906 }, { status: 429, headers: { "Retry-After": "2" } }); });
  await assert.rejects(api("ABCDEFGH", "agent-key"));
  await assert.rejects(api("ABCDEFGH", "device")); assert.equal(requests, 1);
  const env = setup(); env.production(async () => pending);
  assert.equal((await env.resolver.resolveLoginRequest("ABCDEFGH", "device")).environment, "production");
  now += 2001;
  await assert.rejects(api("ABCDEFGH", "device")); assert.equal(requests, 2);
  now += 2001;
});
