import { createHash, randomBytes } from "node:crypto";
import { readFileSync, rmSync, writeFileSync } from "node:fs";
import { request } from "node:https";
import { expect, test, type BrowserContext, type Page } from "@playwright/test";

const f = JSON.parse(readFileSync(process.env.NYXID_SSO_FIXTURE_FILE!, "utf8"));
const profilePath = "/api/v1/users/me";
const logoutPath = "/api/v1/auth/logout";
const sessionCookie = "__Host-nyx_session";
const tenantSessionCookie = "__Host-tenant_session";

async function password(
  page: Page,
  user: { email: string; password: string },
  options: { waitForNavigation?: boolean } = {},
) {
  const login = new URL(page.url());
  await page.locator("input[type=email]").fill(user.email);
  await page.locator("input[type=password]").fill(user.password);
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  if (options.waitForNavigation !== false) {
    await page.waitForURL((url) => url.origin !== login.origin || url.pathname !== login.pathname);
  }
}

async function consent(page: Page) {
  await page.getByRole("button", { name: "Allow access" }).click();
}

async function who(page: Page) {
  try {
    const result = await page.evaluate(async (path) => {
      const response = await fetch(path, { cache: "no-store" });
      return { status: response.status, id: response.ok ? (await response.json()).id : null };
    }, profilePath);
    // Cookie issuance can precede the login page's full-document redirect.
    if (result.status === 200 && new URL(page.url()).pathname === "/login") {
      return { status: 0, id: null };
    }
    return result;
  } catch (error) {
    if (String(error).includes("Execution context was destroyed")) return { status: 0, id: null };
    throw error;
  }
}

async function fixtureControl(action: string, session?: string) {
  const url = new URL(action, `http://127.0.0.1:${f.controlPort}/`);
  if (session) url.searchParams.set("session", session);
  const response = await fetch(url, {
    method: "POST", headers: { Authorization: `Bearer ${f.controlKey}` },
  });
  expect(response.status).toBe(204);
}

async function currentSession(api: ReturnType<typeof transport>, origin: string) {
  const rows = await (await api.get(origin + "/api/v1/sessions")).json<
    { id: string; is_current: boolean; session_expires_at: string }[]
  >();
  const current = rows.find((row) => row.is_current);
  expect(Boolean(current)).toBe(true);
  return current!;
}

async function startFederation(page: Page) {
  await page.goto(f.rpUrl + "/login?return_to=/services");
  await page.getByRole("link", { name: "Continue with NyxID production" }).click();
}

async function allowWhenAsked(page: Page) {
  await expect.poll(() => {
    if (page.url() === "about:blank") return false;
    const url = new URL(page.url());
    return url.pathname === "/oauth-consent" || (url.origin === f.rpUrl && !url.pathname.startsWith("/api/"));
  }).toBe(true);
  if (new URL(page.url()).pathname === "/oauth-consent") await consent(page);
}

type Options = { form?: Record<string, string>; json?: object; headers?: Record<string, string>; maxRedirects?: number };

function transport(context: BrowserContext) {
  async function send(target: string, method: string, opts: Options = {}) {
    const url = new URL(target);
    const cookies = (await context.cookies(target)).filter((cookie) =>
      cookie.domain.startsWith(".")
        ? url.hostname === cookie.domain.slice(1) || url.hostname.endsWith(cookie.domain)
        : url.hostname === cookie.domain,
    );
    const body = opts.form ? new URLSearchParams(opts.form).toString() : opts.json && JSON.stringify(opts.json);
    const contentType = opts.form ? "application/x-www-form-urlencoded" : "application/json";
    return new Promise<{
      status: () => number;
      ok: () => boolean;
      headers: () => Record<string, string>;
      json: <T = Record<string, string>>() => Promise<T>;
    }>((done, fail) => {
      const req = request({
        hostname: "127.0.0.1", port: url.port, servername: url.hostname,
        ca: readFileSync(f.certificate), path: url.pathname + url.search, method,
        headers: {
          Host: url.host,
          Cookie: cookies.map((cookie) => `${cookie.name}=${cookie.value}`).join("; "),
          ...opts.headers,
          ...(body ? { "Content-Type": contentType, "Content-Length": Buffer.byteLength(body) } : {}),
        },
      }, (res) => {
        const chunks: Buffer[] = [];
        res.on("data", (chunk) => chunks.push(chunk));
        res.on("error", fail);
        res.on("end", () => done({
          status: () => res.statusCode!,
          ok: () => res.statusCode! >= 200 && res.statusCode! < 300,
          headers: () => res.headers as Record<string, string>,
          json: async () => JSON.parse(Buffer.concat(chunks).toString("utf8")),
        }));
      });
      req.setTimeout(10_000, () => req.destroy(new Error("Fixture request timed out")));
      req.on("error", fail);
      req.end(body);
    });
  }
  return {
    get: (path: string, opts?: Options) => send(path, "GET", opts),
    post: (path: string, opts?: Options) => send(path, "POST", opts),
    delete: (path: string, opts?: Options) => send(path, "DELETE", opts),
    patch: (path: string, opts?: Options) => send(path, "PATCH", opts),
  };
}

async function browserSessionCookie(context: BrowserContext, origin: string) {
  const host = new URL(origin).hostname;
  return (await context.cookies()).find((cookie) => cookie.name === sessionCookie && cookie.domain === host);
}

async function logout(page: Page) {
  const status = await page.evaluate(async (path) => (await fetch(path, { method: "POST" })).status, logoutPath);
  expect(status).toBe(200);
}

// Check both ends: Chromium must send the host's exact cookie, and the
// receiving server must still accept it. Keep raw credentials out of failures.
async function authenticatedCookie(page: Page, nyxUserId?: string) {
  if (nyxUserId) {
    await expect(page).not.toHaveURL(/\/(?:login|register)(?:[?#]|$)/);
  }
  const url = new URL(nyxUserId ? profilePath : "/session", page.url());
  url.searchParams.set("e2e_session_check", randomBytes(8).toString("hex"));
  const name = nyxUserId ? sessionCookie : tenantSessionCookie;
  const [response, result] = await Promise.all([
    page.waitForResponse((reply) => reply.url() === url.href && reply.request().method() === "GET"),
    page.evaluate(async ({ target, profile }) => {
      const reply = await fetch(target, { cache: "no-store" });
      const id = profile && reply.ok ? (await reply.json()).id : null;
      return { id, nyxCookie: reply.headers.get("x-tenant-nyxid-cookie") };
    }, { target: url.href, profile: Boolean(nyxUserId) }),
  ]);
  expect(response.status(), url.host).toBe(nyxUserId ? 200 : 204);
  if (nyxUserId) expect(result.id).toBe(nyxUserId);
  else expect(result.nyxCookie).toBe("false");

  const scoped = (await page.context().cookies()).filter((c) => c.domain === url.hostname && c.name === name);
  expect(scoped.length, url.host).toBe(1);
  const { value, ...attributes } = scoped[0];
  expect(attributes).toMatchObject({ path: "/", httpOnly: true, secure: true, sameSite: "Lax" });
  const header = await response.request().headerValue("cookie");
  const pairs = (header ?? "").split(";").map((part) => part.trim());
  const authNames = [sessionCookie, tenantSessionCookie, "nyx_session", "nyx_access_token", "nyx_refresh_token"];
  expect(pairs.map((pair) => pair.split("=")[0]).filter((key) => authNames.includes(key)), url.host).toEqual([name]);
  expect(pairs.includes(name + "=" + value), url.host).toBe(true);
  return { ...attributes, digest: createHash("sha256").update(value).digest("hex") };
}

async function signInTenant(page: Page, origin: string) {
  await page.goto(origin + "/start");
  await page.waitForURL((url) => (url.origin === origin && url.pathname === "/")
    || (url.origin === f.providerUrl && url.pathname === "/oauth-consent"));
  if (new URL(page.url()).origin === f.providerUrl) await consent(page);
  await expect(page).toHaveURL(origin + "/");
  await expect(page.getByRole("status")).toHaveText("Signed in to tenant");
}

async function openTenantPopup(page: Page) {
  await page.bringToFront();
  const button = page.getByRole("button", { name: "Sign in with NyxID" });
  await expect(button).toBeEnabled();
  const evidence = async () => test.info().attach("tenant-popup-readiness", {
    body: JSON.stringify(await page.evaluate(() => ({
      origin: location.origin, path: location.pathname, visibility: document.visibilityState,
      focused: document.hasFocus(), handlerAttached: typeof (document.querySelector("#signin") as HTMLButtonElement)?.onclick === "function",
      disabled: (document.querySelector("#signin") as HTMLButtonElement)?.disabled,
      outcome: document.body.dataset.popupOutcome ?? "ready",
    }))), contentType: "application/json",
  });
  await evidence();
  try {
    const [popup] = await Promise.all([page.waitForEvent("popup"), button.click()]);
    return popup;
  } catch (error) {
    await evidence();
    throw error;
  }
}

test("parent-domain cookie collision and independent direct logout on sibling hosts", async ({ page: prod, context }) => {
  const stage = await context.newPage();
  const legacyCookie = (value: string) => ({
    name: "nyx_session", value, domain: `.${f.site}`, path: "/",
    secure: true, httpOnly: true, sameSite: "Lax" as const,
  });
  await context.addCookies([legacyCookie("production-session")]);
  expect((await context.cookies(f.rpUrl)).find((cookie) => cookie.name === "nyx_session")?.value)
    .toBe("production-session");
  await context.addCookies([legacyCookie("staging-session")]);
  expect((await context.cookies(f.providerUrl)).find((cookie) => cookie.name === "nyx_session")?.value)
    .toBe("staging-session");
  await context.addCookies([legacyCookie("production-session-again")]);
  expect((await context.cookies(f.rpUrl)).find((cookie) => cookie.name === "nyx_session")?.value)
    .toBe("production-session-again");
  const api = transport(context);
  for (const origin of [f.providerUrl, f.rpUrl]) {
    const response = await api.get(origin + profilePath);
    expect(response.status()).toBe(401);
    const cookies = response.headers()["set-cookie"] as unknown as string[];
    expect(cookies.some((cookie) => cookie.startsWith("nyx_session=;")
      && cookie.includes(`Domain=${f.site}`) && cookie.includes("Max-Age=0"))).toBe(true);
  }
  await prod.goto(f.providerUrl + profilePath);
  expect((await context.cookies()).some((cookie) => cookie.name === "nyx_session")).toBe(false);

  const signIn = async (page: Page, origin: string, user: typeof f.providerUser, id: string) => {
    await page.goto(origin + "/login?direct=true&enable_email=true&return_to=/services");
    await password(page, user);
    await expect.poll(() => who(page)).toEqual({ status: 200, id });
  };
  await signIn(prod, f.providerUrl, f.providerUser, f.providerId);
  await signIn(stage, f.rpUrl, f.rpUser, f.rpId);
  expect((await context.cookies()).some((cookie) => cookie.name === "nyx_session")).toBe(false);
  const prodCookie = await browserSessionCookie(context, f.providerUrl);
  const stageCookie = await browserSessionCookie(context, f.rpUrl);
  expect(prodCookie).toMatchObject({ path: "/", secure: true, httpOnly: true });
  expect(stageCookie).toMatchObject({ path: "/", secure: true, httpOnly: true });
  expect(prodCookie?.value === stageCookie?.value).toBe(false);
  for (const [page, id] of [[prod, f.providerId], [stage, f.rpId]] as const) {
    await page.reload();
    await expect.poll(() => who(page)).toEqual({ status: 200, id });
  }
  await logout(stage);
  expect((await who(stage)).status).toBe(401);
  expect(await browserSessionCookie(context, f.rpUrl)).toBeUndefined();
  await prod.reload();
  await expect.poll(() => who(prod)).toEqual({ status: 200, id: f.providerId });
  expect(await browserSessionCookie(context, f.providerUrl)).toEqual(prodCookie);

  await signIn(stage, f.rpUrl, f.rpUser, f.rpId);
  const newStageCookie = await browserSessionCookie(context, f.rpUrl);
  await logout(prod);
  expect((await who(prod)).status).toBe(401);
  expect(await browserSessionCookie(context, f.providerUrl)).toBeUndefined();
  await stage.reload();
  await expect.poll(() => who(stage)).toEqual({ status: 200, id: f.rpId });
  expect(await browserSessionCookie(context, f.rpUrl)).toEqual(newStageCookie);
});

test("sibling and CORS reads lose browser authority while explicit native tokens work", async ({ page, context }) => {
  await page.goto(f.providerUrl + "/login?enable_email=true&return_to=/services");
  await password(page, f.providerUser);
  await page.waitForURL(f.providerUrl + "/services");
  await expect.poll(() => who(page)).toEqual({ status: 200, id: f.providerId });
  const api = transport(context);
  for (const headers of [{ Origin: f.tenant }, { Referer: f.rpUrl + "/" }, { "Sec-Fetch-Site": "same-site" }]) {
    expect((await api.get(f.providerUrl + profilePath, { headers })).status()).toBe(401);
    expect((await api.get(f.providerUrl + profilePath, { headers: { ...headers, Authorization: `Bearer ${f.native.access_token}` } })).status()).toBe(200);
  }
  expect((await api.get(f.providerUrl + "/api/v1/ssh/fixture", {
    headers: { Origin: f.tenant, Upgrade: "websocket" },
  })).status()).toBe(403);
  await page.goto(f.tenant);
  const status = await page.evaluate(async (target) => (await fetch(target, { credentials: "include" })).status, f.providerUrl + profilePath);
  expect(status).toBe(401);
});

test("external connector GET and form POST recover and clear the isolated Lax launch proof", async ({ page, context }) => {
  await page.goto(f.providerUrl + "/login?enable_email=true&return_to=/services");
  await password(page, f.providerUser);
  await page.waitForURL(f.providerUrl + "/services");
  await expect.poll(() => who(page)).toEqual({ status: 200, id: f.providerId });
  const api = transport(context);
  const launch = async () => {
    const authorization = await page.evaluate(async (path) => {
      const response = await fetch(path);
      if (!response.ok) throw new Error(`Connector launch failed: ${response.status}`);
      return (await response.json()).authorization_url as string;
    }, `/api/v1/providers/${f.connectorProviderId}/connect/oauth`);
    const url = new URL(authorization);
    expect(url.searchParams.get("redirect_uri")).toBe(f.providerApi + "/api/v1/providers/callback");
    const cookie = (await context.cookies(f.providerUrl)).find((cookie) => cookie.name.startsWith("__Host-nyx_connector_"));
    expect(cookie).toMatchObject({ path: "/", httpOnly: true, secure: true, sameSite: "Lax", domain: new URL(f.providerUrl).hostname });
    return url.searchParams.get("state")!;
  };
  const state = await launch();
  const path = "/api/v1/providers/callback?" + new URLSearchParams({ error: "access_denied", state });
  const bridge = await api.get(f.providerApi + path);
  expect(bridge.status()).toBe(302);
  expect(bridge.headers().location).toBe(f.providerUrl + path);
  await page.goto(f.providerApi + path);
  await expect(page).toHaveURL(/\/providers\/callback\?status=error/);
  expect((await context.cookies(f.providerUrl)).some((cookie) => cookie.name.startsWith("__Host-nyx_connector_"))).toBe(false);

  const postState = await launch();
  const post = await api.post(f.providerApi + "/api/v1/providers/callback", { form: { error: "access_denied", state: postState } });
  expect(post.status()).toBe(303);
  expect(post.headers().location).toMatch(/\/api\/v1\/providers\/callback\/continuation\/[a-f0-9-]+\/resume$/);
  await page.goto(post.headers().location);
  await expect(page).toHaveURL(/\/providers\/callback\?status=error/);
  expect((await context.cookies(f.providerUrl)).some((cookie) => cookie.name.startsWith("__Host-nyx_connector_"))).toBe(false);
});

test("isolated cutover, silent authorization, and native compatibility", async ({ page, context }) => {
  const api = transport(context);
  const providerHost = new URL(f.providerUrl).hostname;
  await context.addCookies([{ name: "nyx_session", value: f.legacyCookie,
    domain: `.${providerHost}`, path: "/", secure: true, httpOnly: true, sameSite: "Lax" }]);
  expect((await api.get(f.providerUrl + profilePath)).status()).toBe(401);
  await context.addCookies([{ name: sessionCookie, value: f.legacyCookie,
    url: f.providerUrl, secure: true, httpOnly: true, sameSite: "Lax" }]);
  expect((await api.get(f.providerUrl + profilePath)).status()).toBe(401);
  expect((await api.get(f.providerApi + profilePath, {
    headers: { Authorization: `Bearer ${f.native.access_token}` },
  })).status()).toBe(200);

  const discovery = await (await api.get(f.providerIssuer + "/.well-known/openid-configuration")).json();
  const oauth = await (await api.get(f.providerApi + "/.well-known/oauth-authorization-server")).json();
  expect(discovery.issuer).toBe(f.providerIssuer);
  expect(discovery.authorization_endpoint).toBe(f.providerUrl + "/oauth/authorize");
  expect(oauth.authorization_endpoint).toBe(discovery.authorization_endpoint);
  expect(discovery.token_endpoint).toBe(f.providerApi + "/oauth/token");

  await page.goto(f.providerUrl + "/login?return_to=/services");
  await password(page, f.providerUser);
  await expect.poll(() => who(page)).toEqual({ status: 200, id: f.providerId });
  const cookies = await context.cookies();
  expect(cookies.some((cookie) => cookie.name === "nyx_session")).toBe(false);
  expect(cookies.find((cookie) => cookie.name === sessionCookie)).toMatchObject({
    domain: providerHost, path: "/", secure: true, httpOnly: true, sameSite: "Lax",
  });
  for (const origin of [f.providerApi, f.rpUrl, f.tenant]) {
    expect(cookies.some((cookie) => cookie.domain === new URL(origin).hostname && cookie.name === sessionCookie)).toBe(false);
  }
  const decision = await api.post(f.providerUrl + logoutPath, {
    headers: { Origin: f.rpUrl },
  });
  expect(decision.status()).toBe(403);
  expect((await who(page)).status).toBe(200);

  const route = "/oauth/authorize?client_id=example&prompt=none&state=a%2Bb&resource=x&resource=y";
  for (const entry of [f.providerApi, f.providerIssuer]) {
    const redirect = await api.get(entry + route, { maxRedirects: 0, headers: { Accept: "text/html" } });
    expect(redirect.status()).toBe(302);
    expect(redirect.headers().location).toBe(f.providerUrl + route);
  }
  const json = await api.get(f.providerApi + route, { maxRedirects: 0, headers: { Accept: "application/json" } });
  expect(json.status()).toBeGreaterThanOrEqual(400);
});

test("staging-first sign-in, independent tabs, and device security revocation", async ({ page: stage, context }) => {
  const api = transport(context);
  await stage.goto(f.rpUrl + "/login?return_to=/services");
  await stage.getByRole("link", { name: "Continue with NyxID production" }).click();
  await expect(stage).toHaveURL(new RegExp(new URL(f.providerUrl).host));
  await password(stage, f.providerUser);
  await consent(stage);
  await expect(stage).toHaveURL(f.rpUrl + "/services");
  await expect.poll(() => who(stage)).toEqual({ status: 200, id: f.rpId });
  expect((await (await api.get(f.rpUrl + profilePath)).json<{ is_admin: boolean }>()).is_admin).toBe(false);
  const prod = await context.newPage();
  await prod.goto(f.providerUrl + "/services");
  await expect.poll(() => who(prod)).toEqual({ status: 200, id: f.providerId });
  const prodCookie = (await browserSessionCookie(context, f.providerUrl))!;

  await logout(stage);
  await prod.reload();
  expect((await who(prod)).id).toBe(f.providerId);
  expect((await browserSessionCookie(context, f.providerUrl))?.expires).toBe(prodCookie.expires);

  await stage.goto(f.rpUrl + "/login?return_to=/services");
  await stage.getByRole("link", { name: "Continue with NyxID production" }).click();
  await expect(stage).toHaveURL(f.rpUrl + "/services");
  expect((await who(stage)).id).toBe(f.rpId);
  const stageCookie = (await browserSessionCookie(context, f.rpUrl))!;
  const sessions = await (await api.get(f.providerUrl + "/api/v1/sessions")).json<{ id: string; is_current: boolean }[]>();
  const sourceId = sessions.find((row) => row.is_current)?.id;
  expect(Boolean(sourceId)).toBe(true);

  writeFileSync(f.outage, "");
  try {
    await expect.poll(async () => (await who(stage)).status).toBe(503);
    expect((await browserSessionCookie(context, f.rpUrl))?.expires).toBe(stageCookie.expires);
    await stage.reload();
    await expect(stage.getByRole("alert").filter({ hasText: "Your session cannot be verified right now." })).toBeVisible();
  } finally {
    rmSync(f.outage, { force: true });
  }
  await stage.getByRole("button", { name: "Try again", exact: true }).click();
  await expect.poll(() => who(stage)).toEqual({ status: 200, id: f.rpId });

  await logout(prod);
  await stage.reload();
  expect((await who(stage)).id).toBe(f.rpId);
  expect((await browserSessionCookie(context, f.rpUrl))?.expires).toBe(stageCookie.expires);
  expect((await api.get(f.providerUrl + profilePath)).status()).toBe(401);
  expect((await api.post(f.rpUrl + "/api/v1/auth/cli-token", { headers: { Origin: f.rpUrl } })).status()).toBe(403);

  await prod.goto(f.providerUrl + "/login?return_to=/services");
  await password(prod, f.providerUser);
  await expect.poll(() => who(prod)).toEqual({ status: 200, id: f.providerId });
  await fixtureControl("delete-provider-session", sourceId);
  const revoke = await api.delete(f.providerUrl + "/api/v1/sessions/" + sourceId, {
    headers: { Origin: f.providerUrl },
  });
  expect(revoke.status()).toBe(204);
  await expect.poll(async () => (await who(stage)).status).toBe(401);
});

test("callback and restricted token contracts", async ({ page, context }) => {
  const api = transport(context);
  await page.goto(f.providerUrl + "/login?return_to=/services");
  await password(page, f.providerUser);
  await expect.poll(() => who(page)).toEqual({ status: 200, id: f.providerId });

  const verifier = randomBytes(32).toString("base64url");
  const csrf = randomBytes(32).toString("hex");
  const nonce = randomBytes(32).toString("hex");
  const redirect = f.rpUrl + "/api/v1/auth/browser-sso/callback";
  const query = new URLSearchParams({
    client_id: f.clientId, redirect_uri: redirect, response_type: "code", scope: "openid",
    code_challenge_method: "S256", code_challenge: createHash("sha256").update(verifier).digest("base64url"),
    state: csrf, nonce,
  });
  let authorize = await api.get(f.providerUrl + "/oauth/authorize?" + query, { maxRedirects: 0 });
  if (new URL(authorize.headers().location).pathname === "/oauth-consent") {
    await page.goto(f.rpUrl + "/login?return_to=/services");
    await page.getByRole("link", { name: "Continue with NyxID production" }).click();
    await consent(page);
    await expect(page).toHaveURL(f.rpUrl + "/services");
    authorize = await api.get(f.providerUrl + "/oauth/authorize?" + query, { maxRedirects: 0 });
    await logout(page);
  }
  expect(authorize.status()).toBe(302);
  const callback = authorize.headers().location;
  const code = new URL(callback).searchParams.get("code");
  expect(Boolean(code)).toBe(true);
  const invalid = await api.get(callback, { maxRedirects: 0 });
  expect(invalid.headers().location).toBe("/login?browser_sso_error=invalid");
  expect(invalid.headers()["cache-control"]).toBe("no-store");
  expect(invalid.headers()["referrer-policy"]).toBe("no-referrer");

  const tokenPath = f.providerApi + "/oauth/token";
  const form = { grant_type: "authorization_code", client_id: f.clientId, client_secret: f.secret,
    redirect_uri: redirect, code: code!, code_verifier: verifier };
  expect((await api.post(tokenPath, { form: { ...form, code_verifier: "a".repeat(43) } })).ok()).toBe(false);
  const redemptions = await Promise.all([1, 2].map(() => api.post(tokenPath, { form })));
  expect(redemptions.filter((response) => response.status() === 200)).toHaveLength(1);
  const { access_token, id_token, token_type, federation_grant, ...other } =
    await redemptions.find((response) => response.ok())!.json();
  expect(token_type).toBe("Bearer");
  expect(other).not.toHaveProperty("refresh_token");
  const payload = JSON.parse(Buffer.from(id_token.split(".")[1], "base64url").toString());
  expect(Object.keys(payload).sort()).toEqual(["at_hash", "aud", "exp", "iat", "iss", "nonce", "sub"]);
  expect(payload.sub).toBe(f.providerId);
  expect(payload.aud).toBe(f.clientId);
  for (const credential of [access_token, id_token, federation_grant]) {
    const headers = { Authorization: `Bearer ${credential}` };
    expect([401, 403]).toContain((await api.get(f.providerApi + profilePath, { headers })).status());
  }
  const info = await api.get(f.providerApi + "/oauth/userinfo", { headers: { Authorization: `Bearer ${access_token}` } });
  expect(await info.json()).toEqual({ sub: f.providerId });
  for (const grant_type of ["refresh_token", "client_credentials", "urn:ietf:params:oauth:grant-type:token-exchange"]) {
    expect((await api.post(tokenPath, { form: { ...form, grant_type } })).ok()).toBe(false);
  }
});

test("reopening a pending tenant login resumes the exact authorization with the existing session", async ({ page, context }) => {
  await page.goto(f.secondTenant + "/start");
  await expect(page).toHaveURL(url => url.origin === f.providerUrl && url.pathname === "/login");
  const pendingLogin = page.url();
  const authorization = new URL(pendingLogin).searchParams.get("return_to")!;
  expect(new URL(authorization).origin).toBe(f.providerUrl);

  const other = await context.newPage();
  await other.goto(f.providerUrl + "/login?return_to=/services");
  // This production-only identity has its own tenant consent.
  await password(other, f.unenrolled);
  await expect.poll(async () => (await who(other)).status).toBe(200);
  const originalCookie = await browserSessionCookie(context, f.providerUrl);

  const resumed = page.waitForRequest(request => request.isNavigationRequest() && request.url() === authorization);
  await page.goto(pendingLogin, { waitUntil: "commit" });
  await resumed;
  await expect.poll(() => {
    const url = new URL(page.url());
    return url.pathname === "/oauth-consent" || url.origin === f.secondTenant;
  }).toBe(true);
  if (new URL(page.url()).pathname === "/oauth-consent") await consent(page);
  await expect(page.getByRole("status")).toHaveText("Signed in to tenant");
  expect(await browserSessionCookie(context, f.providerUrl)).toEqual(originalCookie);
});

test("tenant popup, redirect fallback, existing API URL, and cookie boundary", async ({ page, context }) => {
  const prod = await context.newPage();
  await prod.goto(f.providerUrl + "/login?return_to=/services");
  await password(prod, f.providerUser);
  await expect.poll(() => who(prod)).toEqual({ status: 200, id: f.providerId });

  await page.goto(f.tenant + "/");
  await expect(page.getByRole("status")).toHaveText("Signed out of tenant");
  await (await openTenantPopup(page)).close();
  await expect(page.locator("body")).toHaveAttribute("data-popup-outcome", "cancelled");
  await expect(page.getByRole("button", { name: "Sign in with NyxID" })).toBeEnabled();
  await expect(page.getByRole("status")).toHaveText("Signed out of tenant");
  expect(await page.evaluate(async () => (await fetch("/session")).headers.get("x-tenant-nyxid-cookie"))).toBe("false");

  const popup = await openTenantPopup(page);
  await consent(popup);
  await expect(page.getByRole("status")).toHaveText("Signed in to tenant");
  expect((await context.cookies(f.tenant)).some((cookie) => cookie.name === "__Host-tenant_session")).toBe(true);
  expect(await page.evaluate(async () => (await fetch("/session")).headers.get("x-tenant-nyxid-cookie"))).toBe("false");

  await page.goto(f.secondTenant + "/");
  await page.bringToFront();
  await expect(page.getByRole("button", { name: "Sign in with NyxID" })).toBeEnabled();
  await page.evaluate(() => { window.open = () => null; });
  await page.getByRole("button", { name: "Sign in with NyxID" }).click();
  await expect(page.locator("body")).toHaveAttribute("data-popup-outcome", "blocked");
  await page.getByRole("button", { name: "Continue in this tab" }).click();
  await consent(page);
  await expect(page.getByRole("status")).toHaveText("Signed in to tenant");
  await page.goto(f.secondTenant + "/start?silent=1");
  await expect(page.getByRole("status")).toHaveText("Signed in to tenant");
  const login = await transport(context).get(f.providerUrl + "/login");
  expect(login.headers()["x-frame-options"]).toBe("DENY");
  expect(login.headers()["content-security-policy"]).toContain("frame-ancestors 'none'");
});

test("a signed-in production admin can visit both tenants without sending a NyxID cookie", async ({ page: prod, context }) => {
  await prod.goto(f.providerUrl + "/login?return_to=/services");
  await password(prod, f.providerUser);
  await expect.poll(() => who(prod)).toEqual({ status: 200, id: f.providerId });
  const isAdmin = await prod.evaluate(async (path) => {
    const profile = await fetch(path, { cache: "no-store" });
    return profile.ok && (await profile.json()).is_admin;
  }, profilePath);
  expect(isAdmin).toBe(true);
  const adminSession = await authenticatedCookie(prod, f.providerId);
  const tenant = await context.newPage();
  for (const origin of [f.tenant, f.secondTenant]) {
    // The historical refresh cookie had a narrower path than the session and access cookies.
    for (const path of ["/", "/api/v1/auth/refresh"]) {
      const response = await tenant.goto(origin + path);
      if (!response) throw new Error(`Missing tenant response for ${origin}${path}`);
      expect(response.status()).toBe(200);
      const sent = await response.request().headerValue("cookie");
      const names = (sent ?? "").split(";").map((pair) => pair.trim().split("=")[0]);
      expect(names.filter((name) => /^(?:__Host-)?nyx_/.test(name)), origin + path).toEqual([]);
      expect(response.headers()["x-tenant-nyxid-cookie"], origin + path).toBe("false");
    }
  }
  expect(await authenticatedCookie(prod, f.providerId)).toEqual(adminSession);
});

test("tenant, production and staging sign-ins and logouts preserve the other apps' exact sessions", async ({ page: prod, context }) => {
  const stage = await context.newPage();
  const tenantA = await context.newPage();
  const tenantB = await context.newPage();
  await prod.goto(f.providerUrl + "/login?return_to=/services");
  await password(prod, f.providerUser);
  await expect.poll(() => who(prod)).toEqual({ status: 200, id: f.providerId });
  const originalProd = await authenticatedCookie(prod, f.providerId);

  await startFederation(stage);
  await allowWhenAsked(stage);
  await expect.poll(() => who(stage)).toEqual({ status: 200, id: f.rpId });
  const originalStage = await authenticatedCookie(stage, f.rpId);
  const nyxSessions = () => Promise.all([authenticatedCookie(prod, f.providerId), authenticatedCookie(stage, f.rpId)]);

  await signInTenant(tenantA, f.tenant);
  const originalA = await authenticatedCookie(tenantA);
  await tenantB.goto(f.secondTenant + "/");
  await expect(tenantB.getByRole("status")).toHaveText("Signed out of tenant");
  await signInTenant(tenantB, f.secondTenant);
  const originalB = await authenticatedCookie(tenantB);
  expect(new Set([originalProd, originalStage, originalA, originalB].map((cookie) => cookie.digest)).size).toBe(4);
  expect(await authenticatedCookie(tenantA)).toEqual(originalA);
  expect(await nyxSessions()).toEqual([originalProd, originalStage]);

  // Only the fixture's server clock moves. Browser cookies and NyxID sessions
  // keep their real absolute expiry; /session applies the tenant's own deadline.
  await fixtureControl("advance-tenant-clock");
  expect(await tenantA.evaluate(async () => (await fetch("/session")).status)).toBe(401);
  await tenantA.reload();
  await expect(tenantA.getByRole("status")).toHaveText("Signed out of tenant");
  expect(await authenticatedCookie(tenantB)).toEqual(originalB);
  expect(await nyxSessions()).toEqual([originalProd, originalStage]);
  await signInTenant(tenantA, f.tenant);
  const afterExpiryA = await authenticatedCookie(tenantA);
  expect(afterExpiryA.digest).not.toBe(originalA.digest);
  await fixtureControl("advance-second-tenant-clock");
  expect(await tenantB.evaluate(async () => (await fetch("/session")).status)).toBe(401);
  expect(await authenticatedCookie(tenantA)).toEqual(afterExpiryA);
  expect(await nyxSessions()).toEqual([originalProd, originalStage]);
  await signInTenant(tenantB, f.secondTenant);
  const afterExpiryB = await authenticatedCookie(tenantB);
  expect(afterExpiryB.digest).not.toBe(originalB.digest);

  expect(await tenantA.evaluate(async () => (await fetch("/logout", { method: "POST" })).status)).toBe(204);
  await tenantA.reload();
  await expect(tenantA.getByRole("status")).toHaveText("Signed out of tenant");
  expect((await context.cookies()).some((c) => c.name === tenantSessionCookie && c.domain === new URL(f.tenant).hostname)).toBe(false);
  expect(await authenticatedCookie(tenantB)).toEqual(afterExpiryB);
  expect(await nyxSessions()).toEqual([originalProd, originalStage]);

  await signInTenant(tenantA, f.tenant);
  const newA = await authenticatedCookie(tenantA);
  expect(newA.digest).not.toBe(originalA.digest);
  expect(await tenantB.evaluate(async () => (await fetch("/logout", { method: "POST" })).status)).toBe(204);
  await tenantB.reload();
  await expect(tenantB.getByRole("status")).toHaveText("Signed out of tenant");
  expect(await authenticatedCookie(tenantA)).toEqual(newA);
  expect(await nyxSessions()).toEqual([originalProd, originalStage]);
  await signInTenant(tenantB, f.secondTenant);
  const newB = await authenticatedCookie(tenantB);
  expect(newB.digest).not.toBe(originalB.digest);
  const tenantSessions = () => Promise.all([authenticatedCookie(tenantA), authenticatedCookie(tenantB)]);
  await logout(stage);
  expect((await who(stage)).status).toBe(401);
  expect(await authenticatedCookie(prod, f.providerId)).toEqual(originalProd);
  expect(await tenantSessions()).toEqual([newA, newB]);

  await startFederation(stage);
  await allowWhenAsked(stage);
  await expect.poll(() => who(stage)).toEqual({ status: 200, id: f.rpId });
  const newStage = await authenticatedCookie(stage, f.rpId);
  expect(newStage.digest).not.toBe(originalStage.digest);
  expect(await authenticatedCookie(prod, f.providerId)).toEqual(originalProd);
  await logout(prod);
  expect((await who(prod)).status).toBe(401);
  expect(await authenticatedCookie(stage, f.rpId)).toEqual(newStage);
  expect(await tenantSessions()).toEqual([newA, newB]);

  await prod.goto(f.providerUrl + "/login?return_to=/services");
  await password(prod, f.providerUser);
  await expect.poll(() => who(prod)).toEqual({ status: 200, id: f.providerId });
  expect((await authenticatedCookie(prod, f.providerId)).digest).not.toBe(originalProd.digest);
  expect(await authenticatedCookie(stage, f.rpId)).toEqual(newStage);
  expect(await tenantSessions()).toEqual([newA, newB]);

  const api = transport(context);
  for (const [origin, tab, action] of [[f.rpUrl, stage, "expire-rp"], [f.providerUrl, prod, "expire-provider"]] as const) {
    await fixtureControl(action, (await currentSession(api, origin)).id);
    expect((await who(tab)).status).toBe(401);
    expect(await tenantSessions()).toEqual([newA, newB]);
  }
});

test("normal expiry is independent in both directions", async ({ page: stage, context }) => {
  const api = transport(context);
  const prod = await context.newPage();
  await prod.goto(f.providerUrl + "/login?return_to=/services");
  await password(prod, f.providerUser);
  await expect.poll(() => who(prod)).toEqual({ status: 200, id: f.providerId });

  await startFederation(stage);
  await allowWhenAsked(stage);
  await expect.poll(() => who(stage)).toEqual({ status: 200, id: f.rpId });
  const p1 = await currentSession(api, f.providerUrl);
  const s1 = await currentSession(api, f.rpUrl);
  await fixtureControl("expire-rp", s1.id);
  expect((await api.get(f.rpUrl + profilePath)).status()).toBe(401);
  expect(await currentSession(api, f.providerUrl)).toEqual(p1);

  await startFederation(stage);
  await allowWhenAsked(stage);
  await expect.poll(() => who(stage)).toEqual({ status: 200, id: f.rpId });
  const s2 = await currentSession(api, f.rpUrl);
  expect(s2.id).not.toBe(s1.id);
  await fixtureControl("expire-provider", p1.id);
  expect((await api.get(f.providerUrl + profilePath)).status()).toBe(401);
  expect(await currentSession(api, f.rpUrl)).toEqual(s2);
  await prod.goto(f.providerUrl + "/services");
  await expect(prod.locator("input[type=password]")).toBeVisible();
});

test("unenrolled email collision cannot open a staging session", async ({ page, context }) => {
  const provider = await context.newPage();
  await provider.goto(f.providerUrl + "/login?return_to=/services");
  await password(provider, f.unenrolled);
  await expect.poll(async () => (await who(provider)).status).toBe(200);
  await startFederation(page);
  await allowWhenAsked(page);
  await expect.poll(() => new URL(page.url()).searchParams.get("browser_sso_error")).toBe("denied");
  expect((await transport(context).get(f.rpUrl + profilePath)).status()).toBe(401);
});

test("staging MFA gates issuance and enrollment removal terminates access", async ({ page, context }) => {
  await startFederation(page);
  await password(page, f.mfaProvider, { waitForNavigation: false });
  await allowWhenAsked(page);
  await expect(page.getByRole("heading", { name: "MFA verification" })).toBeVisible();
  expect((await transport(context).get(f.rpUrl + profilePath)).status()).toBe(401);
  expect((await context.cookies()).some((cookie) =>
    cookie.name === "__Host-nyx_mfa_challenge" && cookie.domain === new URL(f.rpUrl).hostname)).toBe(true);
  await page.getByRole("button", { name: /recovery code/i }).click();
  await page.locator("input").last().fill(f.mfaRecovery);
  await page.getByRole("button", { name: "Verify", exact: true }).click();
  await expect.poll(() => who(page)).toEqual({ status: 200, id: f.mfaLocalId });
  expect((await (await transport(context).get(f.rpUrl + profilePath)).json<{ is_admin: boolean }>()).is_admin).toBe(false);
  await fixtureControl("remove-mfa-enrollment");
  expect((await transport(context).get(f.rpUrl + profilePath)).status()).toBe(401);
});

test("rotated provider keys continue existing federation and validate new assertions", async ({ page, context }) => {
  const api = transport(context);
  const prod = await context.newPage();
  await prod.goto(f.providerUrl + "/login?return_to=/services");
  await password(prod, f.providerUser);
  await expect.poll(() => who(prod)).toEqual({ status: 200, id: f.providerId });
  await startFederation(page);
  await allowWhenAsked(page);
  await expect.poll(() => who(page)).toEqual({ status: 200, id: f.rpId });
  const before = await currentSession(api, f.rpUrl);
  const jwks = async () => (await api.get(f.providerApi + "/.well-known/jwks.json")).json<{ keys: { kid: string }[] }>();
  const previousKids = (await jwks()).keys.map((key) => key.kid);
  await fixtureControl("rotate-provider-signer");
  const newKids = (await jwks()).keys.map((key) => key.kid);
  expect(newKids).toHaveLength(previousKids.length + 1);
  expect(newKids).toEqual(expect.arrayContaining(previousKids));
  expect(await currentSession(api, f.rpUrl)).toEqual(before);
  await logout(page);
  await startFederation(page);
  await allowWhenAsked(page);
  await expect.poll(() => who(page)).toEqual({ status: 200, id: f.rpId });
  expect((await currentSession(api, f.rpUrl)).id).not.toBe(before.id);
});

test("first-party browser entry points use the cookie host", async ({ page, context }) => {
  const api = transport(context);
  await page.goto(f.providerUrl + "/login?return_to=/services");
  await password(page, f.providerUser);
  await expect.poll(() => who(page)).toEqual({ status: 200, id: f.providerId });
  const onboarding = await api.get(f.providerUrl + "/api/v1/channel-bots/managed-onboarding/whatsapp");
  expect(onboarding.status()).toBe(200);
  expect((await api.get(f.providerApi + "/api/v1/channel-bots/managed-onboarding/whatsapp")).status()).toBe(401);

  const old = "/nodes/00000000-0000-4000-a000-000000000001/credentials/pending/00000000-0000-4000-a000-000000000002/accept";
  const redirect = await api.get(f.providerApi + old + "?return_to=%2Fnodes");
  expect(redirect.headers().location).toBe(f.providerUrl + old + "?return_to=%2Fnodes");
  const accept = await page.goto(f.providerApi + old + "?return_to=%2Fnodes");
  expect(accept?.status()).toBe(200);
  expect(accept?.headers()["content-security-policy"]).toContain("sha384-");
  expect(accept?.headers()["referrer-policy"]).toBe("no-referrer");
  await expect(page.locator("#credential-accept-root")).toBeAttached();
  expect(await page.locator("script[integrity]").count()).toBeGreaterThan(0);
});

test("Apple web initiation keeps the POST callback and Secure host binding", async ({ page, context }) => {
  const api = transport(context);
  const start = "/api/v1/auth/social/apple";
  const fromLegacyHost = await api.get(f.providerApi + start);
  expect(fromLegacyHost.headers().location).toBe(f.providerUrl + start);
  const web = new URL((await api.get(f.providerUrl + start)).headers().location);
  expect(web.searchParams.get("redirect_uri")).toBe(f.providerUrl + start + "/callback");
  expect(web.searchParams.get("response_mode")).toBe("form_post");

  await page.goto(f.providerUrl + "/login");
  await page.evaluate(async (path) => {
    await fetch(path, { redirect: "manual", credentials: "same-origin" });
  }, start);
  for (const name of ["__Host-nyx_social_state", "__Host-nyx_social_nonce"]) {
    expect((await context.cookies()).find((cookie) => cookie.name === name)).toMatchObject({
      domain: new URL(f.providerUrl).hostname, path: "/", secure: true, httpOnly: true, sameSite: "None",
    });
  }
  const mobileCallback = "nyxid://auth/social/callback";
  const legacyQuery = new URLSearchParams({ client: "mobile", redirect_uri: mobileCallback });
  const retired = new URL((await api.get(f.providerApi + start + "?" + legacyQuery)).headers().location);
  expect(retired.href.split(/[?#]/)[0]).toBe(mobileCallback);
  expect(retired.href).toContain("social_auth_update_required");
  const nativeQuery = new URLSearchParams({
    redirect_uri: mobileCallback, code_challenge_method: "S256",
    code_challenge: createHash("sha256").update(randomBytes(32).toString("base64url")).digest("base64url"),
  });
  const native = new URL((await api.get(f.providerApi + start + "/mobile-code?" + nativeQuery)).headers().location);
  expect(native.searchParams.get("redirect_uri")).toBe(f.providerApi + start + "/callback");
});

test("staging account disable and re-enable cannot restore an older session", async ({ page, context }) => {
  const api = transport(context);
  const prod = await context.newPage();
  await prod.goto(f.providerUrl + "/login?return_to=/services");
  await password(prod, f.providerUser);
  await expect.poll(() => who(prod)).toEqual({ status: 200, id: f.providerId });
  await startFederation(page);
  await allowWhenAsked(page);
  await expect.poll(() => who(page)).toEqual({ status: 200, id: f.rpId });

  const url = f.rpApi + "/api/v1/admin/users/" + f.rpId + "/status";
  for (const is_active of [false, true]) {
    const changed = await api.patch(url, {
      headers: { Authorization: `Bearer ${f.adminAccess}` },
      json: { is_active },
    });
    expect(changed.status()).toBe(200);
    expect((await api.get(f.rpUrl + profilePath)).status()).toBe(401);
    expect((await who(prod)).id).toBe(f.providerId);
  }
});

test("issuer disable and re-enable invalidate federation without reviving an older grant", async ({ page, context }) => {
  const api = transport(context);
  const prod = await context.newPage();
  await prod.goto(f.providerUrl + "/login?return_to=/services");
  await password(prod, f.providerUser);
  await expect.poll(() => who(prod)).toEqual({ status: 200, id: f.providerId });
  await startFederation(page);
  await allowWhenAsked(page);
  await expect.poll(() => who(page)).toEqual({ status: 200, id: f.rpId });

  const url = f.providerApi + "/api/v1/admin/users/" + f.providerId + "/status";
  for (const is_active of [false, true]) {
    const changed = await api.patch(url, {
      headers: { Authorization: `Bearer ${f.providerAdminAccess}` },
      json: { is_active },
    });
    expect(changed.status()).toBe(200);
    await expect.poll(async () => (await api.get(f.rpUrl + profilePath)).status()).toBe(401);
  }
});

test("disabling the restricted registration terminates existing federation", async ({ page, context }) => {
  const api = transport(context);
  const prod = await context.newPage();
  await prod.goto(f.providerUrl + "/login?return_to=/services");
  await password(prod, f.providerUser);
  await expect.poll(() => who(prod)).toEqual({ status: 200, id: f.providerId });
  await startFederation(page);
  await allowWhenAsked(page);
  await expect.poll(() => who(page)).toEqual({ status: 200, id: f.rpId });

  await fixtureControl("disable-restricted-client");
  await expect.poll(async () => (await api.get(f.rpUrl + profilePath)).status()).toBe(401);
  expect((await api.get(f.providerUrl + profilePath)).status()).toBe(200);
  expect((await api.post(f.providerApi + "/oauth/token", {
    form: { client_id: f.clientId, client_secret: f.secret, grant_type: "authorization_code" },
  })).ok()).toBe(false);
});
