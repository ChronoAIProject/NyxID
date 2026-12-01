import { spawn, spawnSync } from "node:child_process";
import assert from "node:assert/strict";
import { createHash, createHmac, randomBytes, randomUUID, X509Certificate } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, openSync, closeSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { request as requestHttp, createServer as plainServer } from "node:http";
import { createServer, get as httpsGet } from "node:https";
import { resolve, join } from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout as wait } from "node:timers/promises";
import { createTenant } from "./browser-sso-tenant.mjs";

const frontend = fileURLToPath(new URL("..", import.meta.url));
const root = resolve(frontend, "..");
const backend = resolve(process.env.NYXID_SSO_SERVER ?? join(root, "target/debug/nyxid-server"));
const mongo = new URL(process.env.NYXID_TEST_DATABASE_URL ?? "mongodb://127.0.0.1:27017/?replicaSet=rs0");
if (mongo.protocol !== "mongodb:" || !["localhost", "127.0.0.1"].includes(mongo.hostname)
    || mongo.username || mongo.password || !mongo.searchParams.has("replicaSet")) {
  throw new Error("Use a dedicated loopback MongoDB replica set for this fixture");
}
if (!existsSync(backend) || !existsSync(join(frontend, "dist/index.html"))) {
  throw new Error("Build nyxid-server and the frontend before running the browser fixture");
}
const dockerArgs = process.env.NYXID_SSO_DOCKER_CONTEXT ? ["--context", process.env.NYXID_SSO_DOCKER_CONTEXT] : [];
const id = randomBytes(6).toString("hex");
const site = process.env.NYXID_SSO_FIXTURE_SITE ?? `sso-${id}.test`;
if (!/^[a-z0-9-]+\.test$/.test(site)) throw new Error("Use a fixture site under .test");
const hosts = [site, ...["rp", "tenant", "second.apps"].map((name) => `${name}.${site}`)];
mkdirSync(join(root, "target"), { recursive: true });
const scratch = mkdtempSync(join(root, "target/browser-sso-"));
const children = [];
const containers = [];
const servers = [];
const databases = [];
const cleanEnv = { PATH: process.env.PATH, LANG: "C", RUST_LOG: "warn" };

function run(command, args, options = {}) {
  const reply = spawnSync(command, args, { cwd: scratch, env: cleanEnv, encoding: "utf8", ...options });
  if (reply.status !== 0) throw new Error(`${command} failed (${reply.status ?? reply.error?.message})\n${reply.stderr ?? ""}`);
  return reply.stdout.trim();
}
const docker = (...args) => run("docker", [...dockerArgs, ...args]);
const dockerHost = () => process.env.NYXID_SSO_DOCKER_HOST ?? "host.docker.internal";
function databaseValue(env, expression) {
  const target = new URL(env.DATABASE_URL);
  target.hostname = dockerHost();
  return JSON.parse(docker("run", "--rm", "mongo:8.0", "mongosh", target.href,
    "--quiet", "--eval", `JSON.stringify(${expression})`));
}

function totp(secret) {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
  const bits = [...secret.replaceAll("=", "").toUpperCase()].map((character) =>
    alphabet.indexOf(character).toString(2).padStart(5, "0")).join("");
  const bytes = Buffer.from((bits.match(/.{8}/g) ?? []).map((chunk) => parseInt(chunk, 2)));
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30_000)));
  const digest = createHmac("sha1", bytes).update(counter).digest();
  const offset = digest.at(-1) & 15;
  return String((digest.readUInt32BE(offset) & 0x7fffffff) % 1_000_000).padStart(6, "0");
}

function proxy(request, response, port) {
  const headers = { ...request.headers };
  for (const name of ["x-forwarded-host", "x-forwarded-for", "x-forwarded-proto", "cf-connecting-ip"]) delete headers[name];
  headers["x-forwarded-host"] = headers.host;
  headers["x-forwarded-proto"] = "https";
  const upstream = requestHttp({ hostname: "127.0.0.1", port, method: request.method, path: request.url, headers }, (reply) => {
    response.writeHead(reply.statusCode, reply.headers);
    reply.pipe(response);
  });
  upstream.on("error", () => { response.writeHead(502).end(); });
  request.pipe(upstream);
}

async function listen(server) {
  servers.push(server);
  await new Promise((done, fail) => server.listen(0, "127.0.0.1", done).once("error", fail));
  return server.address().port;
}

async function ports(count) {
  const reservations = [];
  for (let i = 0; i < count; i++) {
    const server = plainServer();
    reservations.push([server, await listen(server)]);
  }
  for (const [server] of reservations) server.close();
  return reservations.map(([, port]) => port);
}

function startBackend(label, env) {
  const log = openSync(join(scratch, `${label}.log`), "a", 0o600);
  const child = spawn(backend, [], { cwd: scratch, env, stdio: ["ignore", log, log] });
  closeSync(log);
  children.push(child);
  return child;
}

async function stopBackend(child) {
  if (child.exitCode !== null || child.signalCode !== null) return;
  await new Promise((done) => { child.once("exit", done); child.kill("SIGTERM"); });
}

async function healthy(port, child) {
  for (let i = 0; i < 300; i++) {
    if (child.exitCode !== null || child.signalCode !== null) throw new Error("Fixture backend exited; see its log");
    try {
      if ((await fetch(`http://127.0.0.1:${port}/health`, { signal: AbortSignal.timeout(750) })).ok) return;
    } catch { /* server startup */ }
    await wait(250);
  }
  throw new Error("Fixture backend startup timed out");
}

function browserProxy(label, publicOrigin, backendPort, publishedPort) {
  const nginxDir = join(scratch, label);
  mkdirSync(nginxDir);
  const dist = join(frontend, "dist");
  const legal = join(dist, "legal-cache.conf");
  run("python3", [join(frontend, "scripts/render-nginx.py"), "--template", join(frontend, "nginx.conf.template"),
    "--output-dir", nginxDir, "--root", dist, "--legal-cache", legal], {
    env: { ...cleanEnv, BACKEND_URL: `http://${dockerHost()}:${backendPort}`, NYXID_PUBLIC_ORIGIN: publicOrigin },
  });
  const container = `nyxid-browser-sso-${label}-${id}`;
  docker("run", "--detach", "--name", container, "--publish", `127.0.0.1:${publishedPort}:8080`,
    "--mount", `type=bind,src=${nginxDir},dst=${nginxDir},readonly`,
    "--mount", `type=bind,src=${dist},dst=${dist},readonly`,
    "--mount", `type=bind,src=${join(nginxDir, "default.conf")},dst=/etc/nginx/conf.d/default.conf,readonly`,
    "nginx:1.27-alpine");
  containers.push(container);
  docker("exec", container, "nginx", "-t");
  return publishedPort;
}

async function api(port, host, path, method = "GET", body, headers = {}) {
  const response = await fetch(`http://127.0.0.1:${port}${path}`, {
    method, redirect: "manual",
    headers: { "Host": host, ...(body ? { "Content-Type": "application/json" } : {}), ...headers },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!response.ok) throw new Error(`Fixture ${method} ${path} returned ${response.status}`);
  return response;
}

async function setupAdmin(port, host, admin, env) {
  const response = await api(port, host, "/api/v1/auth/setup", "POST", admin, {
    Authorization: `Bearer ${env.NYXID_ADMIN_SETUP_SECRET}`,
  });
  return (await response.json()).user_id;
}

function deployment(label, publicUrl, apiUrl, issuer, port, internal) {
  const db = new URL(mongo);
  db.pathname = `/browser_sso_${label}_${id}`;
  databases.push(db);
  const privateKey = join(scratch, `${label}-private.pem`);
  const publicKey = join(scratch, `${label}-public.pem`);
  run("openssl", ["genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:3072", "-out", privateKey]);
  run("openssl", ["pkey", "-in", privateKey, "-pubout", "-out", publicKey]);
  return {
    ...cleanEnv, RUST_MIN_STACK: "8388608", PORT: String(port), INTERNAL_BIND_ADDR: `127.0.0.1:${internal}`, DATABASE_URL: db.href,
    FRONTEND_URL: publicUrl + (process.env.NYXID_SSO_FRONTEND_TRAILING_SLASH === "true" ? "/" : ""),
    BASE_URL: apiUrl, JWT_ISSUER: issuer, JWT_PRIVATE_KEY_PATH: privateKey,
    JWT_PUBLIC_KEY_PATH: publicKey, ENCRYPTION_KEY: randomBytes(32).toString("hex"),
    EMAIL_AUTH_ENABLED: "true", NYXID_ADMIN_SETUP_SECRET: randomBytes(32).toString("hex"),
    TRUSTED_PROXY_IPS: "127.0.0.1", POSTHOG_ENABLED: "false",
    CREDENTIAL_ACCEPT_DIST_DIR: join(frontend, "dist/credential-accept"), CHAIN_VERIFY_INTERVAL_SECS: "0",
  };
}

try {
  const ca = join(scratch, "ca.pem");
  const caKey = join(scratch, "ca-key.pem");
  const keyFile = join(scratch, "tls-key.pem");
  const certificate = join(scratch, "tls.pem");
  const request = join(scratch, "tls.csr");
  const extensions = join(scratch, "tls-extensions.cnf");
  run("openssl", ["req", "-new", "-newkey", "rsa:2048", "-nodes", "-x509", "-days", "1",
    "-keyout", caKey, "-out", ca, "-subj", "/CN=NyxID browser SSO fixture CA", "-addext", "basicConstraints=critical,CA:TRUE"]);
  run("openssl", ["req", "-new", "-newkey", "rsa:2048", "-nodes",
    "-keyout", keyFile, "-out", request, "-subj", "/CN=localhost"]);
  writeFileSync(extensions, `basicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,${hosts.map((host) => `DNS:${host}`).join(",")}\n`);
  run("openssl", ["x509", "-req", "-in", request, "-CA", ca, "-CAkey", caKey, "-CAcreateserial",
    "-out", certificate, "-days", "1", "-sha256", "-extfile", extensions]);
  const tls = { key: readFileSync(keyFile), cert: readFileSync(certificate) };
  const spki = createHash("sha256").update(new X509Certificate(tls.cert).publicKey.export({ type: "spki", format: "der" })).digest("base64");
  const [providerPort, rpPort, providerInternal, rpInternal, providerWeb, rpWeb] = await ports(6);
  const outage = join(scratch, "issuer-offline");
  const upstream = (req, res) => {
    if (existsSync(outage)) return res.writeHead(503).end();
    proxy(req, res, providerPort);
  };
  const providerApi = `https://localhost:${await listen(createServer(tls, upstream))}`;
  const providerIssuer = `https://localhost:${await listen(createServer(tls, upstream))}`;
  const rpApi = `https://localhost:${await listen(createServer(tls, (req, res) => proxy(req, res, rpPort)))}`;
  const browserTargets = {};
  const browserPort = await listen(createServer(tls, (req, res) => {
    const upstream = browserTargets[req.headers.host];
    if (upstream) return proxy(req, res, upstream);
    res.writeHead(404).end();
  }));
  const [providerUrl, rpUrl, tenant, secondTenant] = hosts.map((host) => `https://${host}:${browserPort}`);
  const providerHost = new URL(providerUrl).host;
  const rpHost = new URL(rpUrl).host;
  const providerEnv = deployment("provider", providerUrl, providerApi, providerIssuer, providerPort, providerInternal);
  const appleKey = join(scratch, "apple-synthetic.pem");
  run("openssl", ["genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256", "-out", appleKey]);
  Object.assign(providerEnv, {
    APPLE_CLIENT_ID: "test.nyxid.synthetic", APPLE_TEAM_ID: "FIXTURE001",
    APPLE_KEY_ID: "FIXTURE002", APPLE_PRIVATE_KEY_PATH: appleKey,
    CORS_ALLOWED_ORIGINS: tenant,
  });
  const rpEnv = deployment("rp", rpUrl, rpApi, rpApi, rpPort, rpInternal);

  const legacy = startBackend("provider-legacy", providerEnv);
  await healthy(providerPort, legacy);
  for (const path of ["/.well-known/openid-configuration", "/.well-known/oauth-authorization-server"]) {
    const metadata = await (await api(providerPort, new URL(providerApi).host, path)).json();
    assert.equal(metadata.authorization_endpoint, providerUrl + "/oauth/authorize");
    assert.equal(metadata.token_endpoint, providerApi + "/oauth/token");
    assert.equal(metadata.issuer, providerIssuer);
  }
  const legacyRoute = "/oauth/authorize?state=keep%2Bthis&resource=a&resource=b";
  const oldLink = await new Promise((done, fail) => {
    httpsGet(providerIssuer + legacyRoute, { ca: readFileSync(ca), headers: { Accept: "text/html" } }, response => {
      response.resume();
      done(response);
    }).on("error", fail);
  });
  assert.equal(oldLink.statusCode, 302);
  assert.equal(oldLink.headers.location, providerUrl + legacyRoute);
  const password = () => randomBytes(24).toString("base64url");
  const providerUser = { email: `source-${id}@example.test`, password: password() };
  const rpUser = { email: `local-${id}@example.test`, password: password() };
  const providerId = await setupAdmin(providerPort, providerHost, providerUser, providerEnv);
  const legacyLogin = await api(providerPort, providerHost, "/api/v1/auth/login", "POST", { ...providerUser, client: "web" });
  const legacyCookie = legacyLogin.headers.getSetCookie().find((value) => value.startsWith("nyx_session=")).split(";")[0].split("=")[1];
  const native = await (await api(providerPort, providerHost, "/api/v1/auth/login", "POST", { ...providerUser, client: "token" })).json();
  await stopBackend(legacy);

  const clientId = randomUUID();
  const secret = password();
  const provisionEnv = { SSO_PROVISION_CLIENT_SECRET: secret,
    SSO_PROVISION_REDIRECT_URI: `${rpUrl}/api/v1/auth/browser-sso/callback` };
  for (const [env, diagnostic] of [
    [{ ...providerEnv, ...provisionEnv, SSO_RESTRICTED_CLIENT_ID: clientId }, "Browser SSO requires BROWSER_COOKIE_ISOLATION"],
    [{ ...providerEnv, ...provisionEnv, SSO_RESTRICTED_CLIENT_ID: clientId, BROWSER_COOKIE_ISOLATION: "true", FRONTEND_URL: "http://invalid.example.test" },
      "Browser cookie isolation requires an HTTPS FRONTEND_URL"],
  ]) {
    const rejected = spawnSync(backend, ["browser-sso-client"], { cwd: scratch, env, encoding: "utf8" });
    assert.notEqual(rejected.status, 0, "Fresh DB SSO requires valid explicit cookie-isolation opt-in");
    assert.ok(rejected.stderr?.includes(diagnostic), `Fresh configuration fails at the expected validation: ${diagnostic}`);
    assert.equal(databaseValue(providerEnv, "db.browser_auth_migrations.countDocuments({})"), 0);
    assert.equal(databaseValue(providerEnv, "db.encryption_key_lifecycle.countDocuments({'initializing.0':{$exists:true}})"), 0);
  }
  Object.assign(providerEnv, { BROWSER_COOKIE_ISOLATION: "true", SSO_RESTRICTED_CLIENT_ID: clientId, BROWSER_LEGACY_COOKIE_DOMAINS: site });
  const legacyDigest = createHash("sha256").update(legacyCookie).digest("hex");
  const legacySession = databaseValue(providerEnv,
    `db.sessions.findOne({token_hash:${JSON.stringify(legacyDigest)},revoked:false,expires_at:{$gt:new Date()}},{_id:1,expires_at:1})`);
  assert.ok(legacySession && typeof legacySession._id === "string",
    "The uncut database has a live legacy browser session");
  const { _id: legacySessionId, expires_at: legacyExpiresAt } = legacySession;
  assert.equal(databaseValue(providerEnv, "db.browser_auth_migrations.countDocuments({})"), 0);
  // Full-binary maintenance preview must not activate cutover, even with the
  // flag enabled and an as-yet unprovisioned restricted SSO registration.
  const preview = spawnSync(backend, ["cleanup-orphans", "--dry-run"], {
    cwd: scratch, env: providerEnv, encoding: "utf8",
  });
  assert.equal(databaseValue(providerEnv, "db.browser_auth_migrations.countDocuments({})"), 0,
    "Maintenance preview leaves the cutover marker absent");
  assert.equal(databaseValue(providerEnv,
    `db.sessions.countDocuments({_id:${JSON.stringify(legacySessionId)},token_hash:${JSON.stringify(legacyDigest)},revoked:false,expires_at:new Date(${JSON.stringify(legacyExpiresAt)})})`), 1,
    "Maintenance preview preserves the exact legacy browser digest and absolute expiry");
  assert.equal(preview.status, 0, preview.stderr);
  assert.ok(preview.stdout.includes("Scanning for orphaned user_endpoints and user_api_keys..."),
    "The maintenance command reaches its cleanup preview");
  run(backend, ["browser-sso-client"], { env: { ...providerEnv, SSO_PROVISION_CLIENT_SECRET: secret,
    SSO_PROVISION_REDIRECT_URI: `${rpUrl}/api/v1/auth/browser-sso/callback` } });
  assert.equal(databaseValue(providerEnv, "db.browser_auth_migrations.countDocuments({})"), 0,
    "Provisioning prepares the client without activating browser cutover");
  assert.equal(databaseValue(providerEnv, `db.sessions.countDocuments({token_hash:${JSON.stringify(createHash("sha256").update(legacyCookie).digest("hex"))}})`), 1,
    "Provisioning preserves the live legacy browser digest");
  let provider = startBackend("provider", providerEnv);
  await healthy(providerPort, provider);
  assert.equal(databaseValue(providerEnv,
    "db.browser_auth_migrations.countDocuments({_id:'browser-session-isolation-v1',cutover_at:{$type:'date'},retired_at:{$type:'date'}})"), 1,
    "Serving startup durably activates and completes browser cutover");
  assert.equal(databaseValue(providerEnv,
    `db.sessions.countDocuments({_id:${JSON.stringify(legacySessionId)},token_hash:'retired-browser-session',revoked:false,expires_at:new Date(${JSON.stringify(legacyExpiresAt)})})`), 1,
    "Serving startup retires the same legacy browser digest while preserving the session lifetime");

  Object.assign(rpEnv, { BROWSER_COOKIE_ISOLATION: "true", SSO_UPSTREAM_ISSUER: providerIssuer,
    BROWSER_LEGACY_COOKIE_DOMAINS: site,
    SSO_UPSTREAM_BROWSER_ORIGIN: providerUrl, SSO_UPSTREAM_CA_FILE: ca,
    SSO_STATUS_MAX_AGE_SECS: "1", SSO_CLIENT_ID: clientId, SSO_CLIENT_SECRET: secret });
  let rp = startBackend("rp", rpEnv);
  await healthy(rpPort, rp);
  const admin = { email: `rp-admin-${id}@example.test`, password: password() };
  const rpAdminId = await setupAdmin(rpPort, rpHost, admin, rpEnv);
  const adminTokens = await (await api(rpPort, rpHost, "/api/v1/auth/login", "POST", { ...admin, client: "token" })).json();
  const rpId = (await (await api(rpPort, rpHost, "/api/v1/admin/users", "POST", { ...rpUser, role: "user" },
    { Authorization: `Bearer ${adminTokens.access_token}` })).json()).id;
  run(backend, ["browser-sso-enroll", "--subject", providerId, "--user", rpId], { env: rpEnv });
  for (const env of [providerEnv, rpEnv]) {
    assert.equal(databaseValue(env, "db.encryption_key_lifecycle.countDocuments({'initializing.0':{$exists:true}})"), 0);
  }
  // Full binary restarts retain configured roles while removing only the flag.
  // Existing DB markers must resolve effective isolation before role validation.
  await Promise.all([stopBackend(provider), stopBackend(rp)]);
  const providerRestart = { ...providerEnv };
  const rpRestart = { ...rpEnv };
  delete providerRestart.BROWSER_COOKIE_ISOLATION;
  delete rpRestart.BROWSER_COOKIE_ISOLATION;
  provider = startBackend("provider", providerRestart);
  rp = startBackend("rp", rpRestart);
  await Promise.all([healthy(providerPort, provider), healthy(rpPort, rp)]);

  const createPerson = async (port, host, bearer, user, role = "user") =>
    (await (await api(port, host, "/api/v1/admin/users", "POST", { ...user, role },
      { Authorization: `Bearer ${bearer}` })).json()).id;
  const securityAdmin = { email: `security-admin-${id}@example.test`, password: password() };
  await createPerson(providerPort, providerHost, native.access_token, securityAdmin, "admin");
  const { access_token: providerAdminAccess } = await (await api(providerPort, providerHost,
    "/api/v1/auth/login", "POST", { ...securityAdmin, client: "token" })).json();
  const unenrolled = { email: rpUser.email, password: password() };
  await createPerson(providerPort, providerHost, native.access_token, unenrolled);
  const mfaProvider = { email: `mfa-source-${id}@example.test`, password: password() };
  const mfaProviderId = await createPerson(providerPort, providerHost, native.access_token, mfaProvider);
  const mfaLocal = { email: `mfa-local-${id}@example.test`, password: password() };
  const mfaLocalId = await createPerson(rpPort, rpHost, adminTokens.access_token, mfaLocal);
  const mfaTokens = await (await api(rpPort, rpHost, "/api/v1/auth/login", "POST", { ...mfaLocal, client: "token" })).json();
  const factorHeaders = { Authorization: `Bearer ${mfaTokens.access_token}` };
  const { secret: factorSecret } = await (await api(rpPort, rpHost, "/api/v1/auth/mfa/setup", "POST", {}, factorHeaders)).json();
  const otp = totp(factorSecret);
  const { recovery_codes: recoveryCodes } = await (await api(rpPort, rpHost,
    "/api/v1/auth/mfa/confirm", "POST", { code: otp }, factorHeaders)).json();
  run(backend, ["browser-sso-enroll", "--subject", mfaProviderId, "--user", mfaLocalId], { env: rpEnv });

  const controlKey = password();
  const tenantClocks = new Map();
  async function control(req, res) {
    if (req.method !== "POST" || req.headers.authorization !== `Bearer ${controlKey}`) {
      return res.writeHead(403).end();
    }
    const url = new URL(req.url, "http://127.0.0.1");
    const session = url.searchParams.get("session");
    if (url.pathname === "/advance-tenant-clock" || url.pathname === "/advance-second-tenant-clock") {
      const origin = url.pathname === "/advance-tenant-clock" ? tenant : secondTenant;
      const clock = tenantClocks.get(origin);
      if (!clock) return res.writeHead(409).end();
      clock.offset += 60 * 60 * 1000;
    } else if (url.pathname === "/expire-provider" || url.pathname === "/expire-rp" || url.pathname === "/delete-provider-session") {
      if (!session || !/^[a-f0-9-]{36}$/.test(session)) return res.writeHead(400).end();
      const isRelyingParty = url.pathname === "/expire-rp";
      const target = new URL(isRelyingParty ? rpEnv.DATABASE_URL : providerEnv.DATABASE_URL);
      target.hostname = dockerHost();
      const filter = JSON.stringify({ _id: session, user_id: isRelyingParty ? rpId : providerId });
      const action = url.pathname === "/delete-provider-session"
        ? `db.sessions.deleteOne(${filter})`
        : `db.sessions.updateOne(${filter}, {$set:{expires_at:new Date(0)}})`;
      docker("run", "--rm", "mongo:8.0", "mongosh", target.href, "--quiet", "--eval", action);
    } else if (url.pathname === "/remove-mfa-enrollment") {
      run(backend, ["browser-sso-enroll", "--subject", mfaProviderId, "--user", mfaLocalId, "--remove"], { env: rpEnv });
    } else if (url.pathname === "/disable-restricted-client") {
      run(backend, ["browser-sso-client", "--disable"], { env: providerEnv });
    } else if (url.pathname === "/rotate-provider-signer") {
      const hmac = join(scratch, "pinned-hmac.json");
      run(backend, ["export-hmac-keyset", "--path", hmac], { env: providerEnv });
      const retained = providerEnv.JWT_PUBLIC_KEY_PATH;
      const rotated = join(scratch, "rotated-private.pem");
      const publicKey = join(scratch, "rotated-public.pem");
      run("openssl", ["genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:3072", "-out", rotated]);
      run("openssl", ["pkey", "-in", rotated, "-pubout", "-out", publicKey]);
      await stopBackend(provider);
      provider = startBackend("provider", { ...providerEnv, HMAC_KEYSET_PATH: hmac,
        JWT_PRIVATE_KEY_PATH: rotated, JWT_PUBLIC_KEY_PATH: publicKey, JWT_RETAINED_PUBLIC_KEY_PATHS: retained });
      await healthy(providerPort, provider);
    } else {
      return res.writeHead(404).end();
    }
    return res.writeHead(204).end();
  }
  const controlPort = await listen(plainServer((req, res) => {
    control(req, res).catch((error) => {
      console.error(error.message);
      res.writeHead(500).end();
    });
  }));

  browserTargets[providerHost] = browserProxy("provider", providerUrl, providerPort, providerWeb);
  browserTargets[rpHost] = browserProxy("rp", rpUrl, rpPort, rpWeb);

  const sdk = (filename) => readFileSync(join(root, "sdk/oauth-core/dist", filename));
  for (const [tenantOrigin, authorize] of [
    [tenant, providerApi + "/oauth/authorize"],
    [secondTenant, providerUrl + "/oauth/authorize"],
  ]) {
    const registration = await (await api(providerPort, new URL(providerApi).host, "/oauth/register", "POST", {
      client_name: new URL(tenantOrigin).hostname, redirect_uris: [tenantOrigin + "/callback"],
      scope: "openid", token_endpoint_auth_method: "none", grant_types: ["authorization_code"],
      response_types: ["code"],
    })).json();
    const clock = { offset: 0 };
    tenantClocks.set(tenantOrigin, clock);
    const tenantServer = createTenant({
      now: () => Date.now() + clock.offset,
      origin: tenantOrigin, api: providerApi, authorization: authorize, clientId: registration.client_id,
      ca: readFileSync(ca), popupJs: sdk("tenant-popup.js"), servicesJs: sdk("services.js"), webhooksJs: sdk("webhooks.js"),
    }, sdk("index.js"));
    browserTargets[new URL(tenantOrigin).host] = await listen(tenantServer);
  }

  const fixtureFile = join(scratch, "fixture.json");
  const connectorReply = await api(providerPort, providerHost, "/api/v1/providers", "POST", {
    name: "Isolated connector fixture", slug: `isolated-connector-${id}`, provider_type: "oauth2",
    credential_mode: "admin", authorization_url: "https://connector.example.test/authorize",
    token_url: "https://connector.example.test/token", client_id: "fixture-client",
    client_secret: password(), default_scopes: ["read"], supports_pkce: true,
  }, { Authorization: `Bearer ${native.access_token}` });
  assert.equal(connectorReply.status, 200);
  const connectorProviderId = (await connectorReply.json()).id;
  writeFileSync(fixtureFile, JSON.stringify({ providerUrl, providerIssuer, providerApi, rpUrl, rpApi,
    providerUser, rpUser, providerId, rpId, rpAdminId, legacyCookie, native, tenant, secondTenant,
    clientId, secret, spki, site, outage, certificate: ca, controlPort, controlKey,
    unenrolled, mfaProvider, mfaLocalId, mfaRecovery: recoveryCodes[0], adminAccess: adminTokens.access_token,
    providerAdminAccess, connectorProviderId }), { mode: 0o600 });
  const playwright = spawn(process.execPath, [join(frontend, "node_modules/@playwright/test/cli.js"),
    "test", "--config", "playwright.browser-sso.config.ts", ...process.argv.slice(2)], {
    cwd: frontend, env: { ...process.env, NYXID_SSO_FIXTURE_FILE: fixtureFile }, stdio: "inherit",
  });
  process.exitCode = await new Promise((done) => playwright.once("exit", (code) => done(code ?? 1)));
} catch (error) {
  console.error(error.message);
  for (const name of containers) {
    spawnSync("docker", [...dockerArgs, "logs", "--tail", "8", name], { env: cleanEnv, stdio: "inherit" });
  }
  for (const name of ["provider-legacy", "provider", "rp"]) {
    const log = join(scratch, `${name}.log`);
    if (existsSync(log)) console.error(readFileSync(log, "utf8").split("\n").slice(-12).join("\n"));
  }
  process.exitCode = 1;
} finally {
  await Promise.all(children.map(stopBackend));
  for (const server of servers) server.closeAllConnections?.();
  for (const server of servers) server.close();
  for (const name of containers) docker("rm", "-f", name);
  for (const db of databases) {
    try {
      db.hostname = dockerHost();
      docker("run", "--rm", "mongo:8.0", "mongosh", db.href, "--quiet", "--eval", "db.dropDatabase()");
    } catch {
      console.warn(`Could not remove disposable MongoDB database ${db.pathname.slice(1)}`);
    }
  }
  rmSync(scratch, { recursive: true, force: true });
}
