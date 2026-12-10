import assert from "node:assert/strict";
import test from "node:test";
import { ApiError } from "../../lib/api/ApiError";
import { buildApiError } from "../../lib/api/responseError";
import { createBillingApi } from "./billingTransport";
import { allowanceFixture, grantFixture, organizationsFixture, ORG_ADMIN, usageFixture, walletFixture } from "./billingFixtures";

test("every billing request is an explicit GET, with no body, provisioning, topup or checkout request", async () => {
  const requests: Array<{ path: string; options: unknown }> = [];
  const controller = new AbortController();
  const api = createBillingApi(async (path, options) => {
    requests.push({ path, options });
    assert.equal(options.method, "GET");
    assert.equal("body" in options, false);
    assert.equal(options.signal, controller.signal);
    if (path === "/billing/wallet/readiness") return { status: "provisioning", reason: "setup_pending", retryable: true, retry_after_seconds: 5, wallet: null };
    if (path === "/billing/wallet/view") return walletFixture;
    if (path.startsWith("/billing/usage")) return { ...usageFixture, period: new URLSearchParams(path.split("?")[1]).get("period") };
    if (path.startsWith("/billing/grants")) return { grants: [grantFixture] };
    if (path.startsWith("/billing/allowances")) return { allowances: [allowanceFixture] };
    if (path === "/orgs") return organizationsFixture;
    throw new Error("Unexpected request");
  });
  await api.readiness(controller.signal);
  await api.wallet(controller.signal);
  for (const period of ["24h", "7d", "30d"] as const) await api.usage(period, controller.signal);
  await api.grants(undefined, controller.signal);
  await api.allowances(undefined, controller.signal);
  await api.grants(ORG_ADMIN, controller.signal);
  await api.allowances(ORG_ADMIN, controller.signal);
  await api.organizations(controller.signal);
  assert.deepEqual(requests.map(({ path }) => path), [
    "/billing/wallet/readiness", "/billing/wallet/view", "/billing/usage?period=24h", "/billing/usage?period=7d", "/billing/usage?period=30d",
    "/billing/grants", "/billing/allowances", `/billing/grants?owner_id=${ORG_ADMIN}`,
    `/billing/allowances?owner_id=${ORG_ADMIN}`, "/orgs",
  ]);
  assert.equal(requests.some(({ path }) => path === "/billing/wallet" || /topup|checkout/.test(path)), false);
  assert.deepEqual(Object.keys(api).sort(), ["allowances", "bill", "documentLink", "grants", "invoices", "organizations", "readiness", "topups", "usage", "wallet"]);
});

test("wallet absence is explicit null and an old server 404 never falls back to provisioning GET", async () => {
  const paths: string[] = [];
  const api = createBillingApi(async (path) => {
    paths.push(path);
    throw new ApiError({ statusCode: 404, errorKey: "not_found", errorCode: 1004, message: "Route not found" });
  });
  assert.deepEqual(await api.wallet(), { kind: "unsupported" });
  assert.deepEqual(paths, ["/billing/wallet/view"]);
  assert.deepEqual(await createBillingApi(async () => null).wallet(), { kind: "ready", data: null });
  assert.equal((await createBillingApi(async () => walletFixture).wallet()).kind, "ready");
});

test("read-only records validate owner, page, and secure document paths and exclude checkout data", async () => {
  const owner = { accountId: "person", organizationId: ORG_ADMIN };
  const row = { id: "synthetic-order", amount_credits: 20, status: "pending", created_at: "2026-12-07T00:00:00Z", checkout_url: "https://example.test/checkout" };
  const reply = { owner_id: ORG_ADMIN, page: 1, per_page: 10, total: 1, topups: [row] };
  const receipt = { kind: "stripeReceipt" as const, id: row.id };
  const api = createBillingApi(async (path, options) => {
    assert.equal(options.method, "GET");
    if (path === `/billing/topups/${row.id}/document?owner_id=${ORG_ADMIN}`) return { file_url: "https://invoice.stripe.com/test" };
    assert.equal(path, `/billing/topups?page=1&per_page=10&owner_id=${ORG_ADMIN}`);
    return reply;
  });
  const result = await api.topups(owner, 1);
  assert.equal(result.kind, "ready");
  if (result.kind === "ready") assert.equal("checkout_url" in result.data.topups[0]!, false);
  assert.equal((await api.documentLink(receipt, owner)).kind, "ready");
  await assert.rejects(createBillingApi(async () => ({ ...reply, owner_id: "person" })).topups(owner, 1), /different billing account/);
  await assert.rejects(createBillingApi(async () => ({ ...reply, page: 2 })).topups(owner, 1), /different billing page/);
  await assert.rejects(createBillingApi(async () => usageFixture).usage("30d", undefined, owner), /different billing account/);
  await assert.rejects(createBillingApi(async () => ({ file_url: "https://user@example.test/receipt" })).documentLink(receipt, owner));
  assert.throws(() => api.documentLink({ ...receipt, id: "../checkout" }, owner));
});

test("invalid selectors are rejected before a request can be sent", async () => {
  let requests = 0;
  const api = createBillingApi(async () => { requests++; return {}; });
  assert.throws(() => api.grants("org&owner_id=another"));
  assert.throws(() => api.allowances("".padStart(100, "x")));
  await assert.rejects(api.usage("all" as "30d"));
  assert.equal(requests, 0);
});

test("unsupported and disabled responses are honest states, not fabricated empty balances", async () => {
  for (const error of [
    new ApiError({ statusCode: 404, errorKey: "not_found", errorCode: 1004, message: "Route not found" }),
    new ApiError({ statusCode: 402, errorKey: "billing_not_configured", errorCode: 11301, message: "Billing unavailable" }),
    new ApiError({ statusCode: 403, errorKey: "forbidden", errorCode: 1003, message: "Billing is not enabled for this account" }),
  ]) {
    const api = createBillingApi(async () => { throw error; });
    assert.deepEqual(await api.grants(), { kind: error.statusCode === 404 ? "unsupported" : "disabled" });
  }
  for (const payload of [{ enabled: false }, { billing_enabled: false }]) {
    assert.deepEqual(await createBillingApi(async () => payload).allowances(), { kind: "disabled" });
  }
  const denied = new ApiError({ statusCode: 403, errorKey: "forbidden", errorCode: 1003, message: "Org access denied" });
  await assert.rejects(createBillingApi(async () => { throw denied; }).grants(ORG_ADMIN), (error) => error === denied);
});

test("bad payloads and wrong usage periods fail visibly and a read may be retried", async () => {
  let requests = 0;
  const api = createBillingApi(async () => {
    requests++;
    return requests === 1 ? {} : usageFixture;
  });
  await assert.rejects(api.usage("30d"));
  assert.equal((await api.usage("30d")).kind, "ready");
  await assert.rejects(createBillingApi(async () => usageFixture).usage("7d"), /different usage period/);
  assert.equal(requests, 2);
});

test("the backend rollout refusal remains disabled across native reads without hiding other forbidden responses", async () => {
  const reads = (api: ReturnType<typeof createBillingApi>) => [
    () => api.readiness(), () => api.wallet(), () => api.grants(),
    () => api.allowances(), () => api.usage("30d"),
  ];
  const disabled = buildApiError({
    error: "forbidden", error_code: 1002,
    message: "Forbidden: Billing is not enabled for this account",
  }, 403);
  for (const read of reads(createBillingApi(async () => { throw disabled; }))) {
    assert.deepEqual(await read(), { kind: "disabled" });
  }
  const denied = buildApiError({
    error: "forbidden", error_code: 1002,
    message: "Forbidden: You do not have access to this owner's billing details",
  }, 403);
  for (const read of reads(createBillingApi(async () => { throw denied; }))) {
    await assert.rejects(read(), (cause) => cause === denied);
  }
});

test("readiness compatibility uses only the new read route, strips rich wallet data, and propagates real refusals", async () => {
  for (const statusCode of [404, 405]) {
    const paths: string[] = [];
    const api = createBillingApi(async (path) => { paths.push(path); throw new ApiError({ statusCode, errorKey: "not_found", errorCode: 1004, message: "Unsupported" }); });
    assert.deepEqual(await api.readiness(), { kind: "unsupported" });
    assert.deepEqual(paths, ["/billing/wallet/readiness"]);
  }
  assert.deepEqual(await createBillingApi(async () => ({ status: "ready", reason: null, retryable: false, retry_after_seconds: null, wallet: { lago_wallet_id: "unused" } })).readiness(),
    { kind: "ready", data: { status: "ready", reason: null, retryable: false, retryAfterSeconds: null } });
  for (const statusCode of [401, 403, 500]) {
    const error = new ApiError({ statusCode, errorKey: "refused", errorCode: 1003, message: "Refused" });
    await assert.rejects(createBillingApi(async () => { throw error; }).readiness(), (cause) => cause === error);
  }
  await assert.rejects(createBillingApi(async () => null).readiness());
});


test("readiness preserves transport-mapped disabled responses", async () => {
  for (const error of [
    new ApiError({ statusCode: 402, errorKey: "billing_not_configured", errorCode: 11301, message: "Unconfigured" }),
    new ApiError({ statusCode: 402, errorKey: "billing_disabled", errorCode: 11301, message: "Disabled" }),
    new ApiError({ statusCode: 403, errorKey: "forbidden", errorCode: 1003, message: "Billing is not enabled for this account" }),
  ]) assert.deepEqual(await createBillingApi(async () => { throw error; }).readiness(), { kind: "disabled" });
});
