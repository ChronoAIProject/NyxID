import { createHash, randomBytes } from "node:crypto";
import { request } from "node:https";
import { createServer } from "node:http";

const random = () => randomBytes(32).toString("base64url");
const cookie = (req, name) => (req.headers.cookie ?? "").split(";").map((part) => part.trim())
  .find((part) => part.startsWith(name + "="))?.slice(name.length + 1);

export function createTenant(config, sdk) {
  const pending = new Map();
  const sessions = new Map();
  const now = config.now ?? Date.now;
  const sessionTtlMs = config.sessionTtlMs ?? 60 * 60 * 1000;
  const callback = config.origin + "/callback";
  function token(form) {
    const body = new URLSearchParams(form).toString();
    return new Promise((done, fail) => {
      const upstream = request(config.api + "/oauth/token", {
        method: "POST", ca: config.ca,
        headers: { "Content-Type": "application/x-www-form-urlencoded", "Content-Length": Buffer.byteLength(body) },
      }, (response) => {
        response.resume();
        response.on("end", () => done(response.statusCode === 200));
      });
      upstream.on("error", fail);
      upstream.end(body);
    });
  }
  const ui = `import { openTenantLoginPopup, notifyTenantLoginPopup } from "/sdk.js";
const btn = document.querySelector("#signin");
const fallback = document.querySelector("#redirect");
async function render() {
  const response = await fetch("/session");
  document.querySelector("#status").textContent = response.ok ? "Signed in to tenant" : "Signed out of tenant";
}
const attempt = document.body.dataset.attempt;
if (attempt) notifyTenantLoginPopup(attempt);
btn.onclick = () => {
  fallback.hidden = true;
  document.body.dataset.popupOutcome = "pending";
  const flow = openTenantLoginPopup("/start");
  if (flow.status === "blocked") {
    document.body.dataset.popupOutcome = "blocked";
    fallback.hidden = false;
    fallback.onclick = flow.redirect;
  } else {
    btn.disabled = true;
    flow.completion.then(async (outcome) => {
      document.body.dataset.popupOutcome = outcome;
      await render();
      btn.disabled = false;
    });
  }
};
btn.disabled = false;
render();`;
  return createServer(async (req, res) => {
    const url = new URL(req.url, config.origin);
    const receivedNyxCookie = (req.headers.cookie ?? "").split(";").some((part) =>
      /^(?:__Host-)?nyx_/.test(part.trimStart()));
    res.setHeader("X-Tenant-NyxID-Cookie", String(receivedNyxCookie));
    const respond = (status, body = "", headers = {}) => res.writeHead(status, { "Cache-Control": "no-store", ...headers }).end(body);
    try {
      if (url.pathname === "/start") {
        const attempt = url.searchParams.get("nyxid_popup_attempt") ?? "";
        if (attempt && !/^[a-f0-9-]{36}$/.test(attempt)) return respond(400);
        const state = random();
        const browser = random();
        const verifier = random();
        pending.set(state, { attempt, browser, verifier, createdAt: Date.now() });
        const authorize = new URL(config.authorization);
        authorize.search = new URLSearchParams({
          client_id: config.clientId, redirect_uri: callback, response_type: "code", state, scope: "openid",
          code_challenge_method: "S256", code_challenge: createHash("sha256").update(verifier).digest("base64url"),
          ...(url.searchParams.has("silent") ? { prompt: "none" } : {}),
        }).toString();
        return respond(302, "", {
          Location: authorize.href, "Set-Cookie": `__Host-tenant_state=${browser}; Secure; HttpOnly; Path=/; SameSite=Lax; Max-Age=300`,
        });
      }
      if (url.pathname === "/callback") {
        const state = url.searchParams.get("state");
        const row = pending.get(state);
        if (!row || Date.now() - row.createdAt > 300_000 || row.browser !== cookie(req, "__Host-tenant_state")) return respond(400);
        pending.delete(state);
        if (url.searchParams.get("error")) {
          return respond(302, "", { Location: "/?error=" + encodeURIComponent(url.searchParams.get("error")) });
        }
        const accepted = await token({ client_id: config.clientId, grant_type: "authorization_code",
          redirect_uri: callback, code_verifier: row.verifier, code: url.searchParams.get("code") });
        if (!accepted) return respond(401);
        const session = random();
        sessions.set(session, now() + sessionTtlMs);
        return respond(302, "", {
          Location: row.attempt ? "/?complete=" + row.attempt : "/",
          "Referrer-Policy": "no-referrer",
          "Set-Cookie": [
            "__Host-tenant_state=; Secure; HttpOnly; Path=/; SameSite=Lax; Max-Age=0",
            `__Host-tenant_session=${session}; Secure; HttpOnly; Path=/; SameSite=Lax`,
          ],
        });
      }
      if (url.pathname === "/session") {
        const session = cookie(req, "__Host-tenant_session");
        const expires = sessions.get(session);
        if (expires === undefined || expires <= now()) {
          sessions.delete(session);
          return respond(401);
        }
        return respond(204);
      }
      if (url.pathname === "/logout") {
        if (req.method !== "POST") return respond(405, "", { Allow: "POST" });
        if (req.headers.origin !== config.origin) return respond(403);
        sessions.delete(cookie(req, "__Host-tenant_session"));
        return respond(204, "", {
          "Set-Cookie": "__Host-tenant_session=; Secure; HttpOnly; Path=/; SameSite=Lax; Max-Age=0",
        });
      }
      if (url.pathname === "/sdk.js") return respond(200, sdk, { "Content-Type": "text/javascript" });
      if (url.pathname === "/tenant-popup.js") return respond(200, config.popupJs, { "Content-Type": "text/javascript" });
      if (url.pathname === "/services.js") return respond(200, config.servicesJs, { "Content-Type": "text/javascript" });
      if (url.pathname === "/webhooks.js") return respond(200, config.webhooksJs, { "Content-Type": "text/javascript" });
      if (url.pathname === "/ui.js") return respond(200, ui, { "Content-Type": "text/javascript" });
      const attempt = url.searchParams.get("complete") ?? "";
      return respond(200, `<!doctype html><body data-attempt="${/^[a-f0-9-]{36}$/.test(attempt) ? attempt : ""}">
        <main><button id="signin" disabled>Sign in with NyxID</button><button id="redirect" hidden>Continue in this tab</button>
        <div id="status" role="status"></div></main><script type="module" src="/ui.js"></script></body>`,
      { "Content-Type": "text/html; charset=utf-8", "Referrer-Policy": "no-referrer" });
    } catch {
      respond(502);
    }
  });
}
