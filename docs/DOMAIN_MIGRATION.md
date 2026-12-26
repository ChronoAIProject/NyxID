# Domain migration

NyxID can serve old and new API origins from the same backend while minting URLs
with the current `BASE_URL`. Alias settings are opt-in. With them unset, token
verification, URL checks and cookie domains retain their existing behavior.
This runbook changes no production configuration by itself.

The planned migration is:

| Surface | Existing | Target |
| --- | --- | --- |
| Browser app | `https://nyx.chrono-ai.fun` | `https://nyxid.ai` |
| API | `https://nyx-api.chrono-ai.fun` | `https://api.nyxid.ai` |

Both API hosts must serve the same backend, database and signing keys. Do **not**
redirect the old API: redirects can discard authorization, change POSTs, break
WebSocket upgrades and invalidate signatures. The old browser host can redirect
pages after cutover. Existing bearer/API-key clients continue using their stored
URLs. Browser cookies cannot move between unrelated domains; users sign in once
on the new site. Existing session lifetimes and refresh/revocation rules still
apply.

## 1. Prepare and register both destinations

- Deploy the alias-capable server to **every replica** with aliases unset first.
  Preserve MongoDB data, JWT active/retained keys, encryption keys and all client
  registrations. Do not rotate keys or revoke sessions as part of the move.
- Inventory URLs in clients, provider configuration, catalog entries, webhooks,
  gateway profiles, deployment manifests and monitoring. Capture the current
  effective `JWT_ISSUER`, audience (`JWT_AUDIENCE` or `BASE_URL`), `COOKIE_DOMAIN`,
  CORS/CSRF settings and proxy trust ranges. An explicitly customized issuer is
  not inferred from the old API hostname: keep it pinned until consumers migrate.
- Provision DNS, certificates and ingress for both API origins. Route both to the
  same backend, including `/oauth`, `/mcp`, WebSockets, callbacks, catalog assets
  and specs. Preserve path/query bytes. Overwrite forwarded headers at ingress;
  configure `TRUSTED_PROXY_IPS` narrowly. Cookie alias selection honors a single
  `X-Forwarded-Host` only from those trusted peers, otherwise Host. A comma chain
  or malformed authority is never trusted. RFC `Forwarded` is not used here.
- Add the **new redirect URI alongside the old** in Google, GitHub, Apple, X and
  every connected OAuth provider. Register the exact paths emitted by NyxID;
  do not assume all providers share a callback path. Review Apple return URLs
  and verified domains, Google consent/authorized domains, GitHub OAuth apps,
  X callback restrictions, and each provider's client-secret/domain rules.
  Providers that permit only one callback may need a second registration and
  a coordinated migration. Keep old callbacks reachable for in-flight logins.
- Re-register/update IFTTT service OAuth settings as required by IFTTT. Add the
  new Meta app domains, valid OAuth redirects and webhook callback URLs. Update
  the Lago webhook destination while preserving its secret and event dedupe.
  Keep Telegram manager/bot, Twilio and other webhook URLs alive on the old API
  until their configurations are migrated. Do not regenerate webhook secrets.
- Prepare the new frontend's nginx `BACKEND_URL`, `NYXID_PUBLIC_ORIGIN`, CSP and
  browser connect-origin configuration. These are separate deployment controls;
  backend alias settings do not rewrite the frontend image or ingress.

## 2. Preconfigure verification overlap

While the old origins are still canonical, deploy aliases for the new origins
on all replicas. Explicitly pin the **existing** issuer and audience before
changing either base URL. For the standard production defaults:

```dotenv
BASE_URL=https://nyx-api.chrono-ai.fun
FRONTEND_URL=https://nyx.chrono-ai.fun
JWT_ISSUER=https://nyx-api.chrono-ai.fun
JWT_AUDIENCE=https://nyx-api.chrono-ai.fun
BASE_URL_ALIASES=https://api.nyxid.ai
FRONTEND_URL_ALIASES=https://nyxid.ai
```

If the existing issuer is different, use that actual value. NyxID verifies
tokens against `JWT_ISSUER`, `BASE_URL` and the API aliases. Audiences use
the same list with the default audience in place of the default issuer.
The default comes first and duplicates are removed. Keep discovery and
JWKS reachable on both hosts with the same keys.

Aliases are comma-separated HTTPS **origins**, without paths, userinfo, queries
or fragments; one trailing slash is allowed and removed. At most 32 entries per
list. Frontend aliases do not grant JWT trust. Never add an origin you do not
control. No request Host or forwarded header expands the configured trust set.

## 3. Flip canonical origins

After all replicas understand both origins, deploy:

```dotenv
BASE_URL=https://api.nyxid.ai
FRONTEND_URL=https://nyxid.ai
JWT_ISSUER=https://nyx-api.chrono-ai.fun
JWT_AUDIENCE=https://nyx-api.chrono-ai.fun
BASE_URL_ALIASES=https://nyx-api.chrono-ai.fun
FRONTEND_URL_ALIASES=https://nyx.chrono-ai.fun
COOKIE_DOMAIN=.nyxid.ai
COOKIE_DOMAIN_ALIASES=.chrono-ai.fun
```

The cookie example assumes `.chrono-ai.fun` was the old cookie domain. Use the
actual previously deployed domain and the narrowest appropriate scope; do not
broaden cookie access across sibling applications casually. Cookie aliases are
configured DNS domains, not URLs. On an old API callback, NyxID uses the matching
alias domain for its auth cookies, including clearing cookies. Social provider
authorization and code exchange also use the matched configured API origin for
`redirect_uri`, so a callback on the old host keeps its original URI. The new host uses
`COOKIE_DOMAIN`. Aliases do not copy a browser session to the new site. If the old
configuration used host-only cookies, test the callback flow and cookie cleanup
explicitly: a configured Domain cookie is not identical to a host-only cookie.

On startup, NyxID rewrites stored `openapi_spec_url` values in catalog services and
user endpoints from an API alias to the current base **only** for exact registered
`/api/v1/catalog-specs/...` paths. Unknown specs, query/fragment variants and
foreign origins stay untouched. Updates compare the old value before writing and
are idempotent. The existing hosted-spec resolver already uses compiled NyxID
overlays for recognized paths without fetching that host; that behavior is
preserved. No remote spec gains permission to provide NyxID-owned extensions.

Resource URIs and delegation resources compare alias/current origins as
equivalent; newly minted resource URLs use the canonical base. DPoP verification
accepts proofs for either configured API origin and retains its replay fence.
Twilio verifies against each configured API base without changing signed bytes.
Catalog icon references and existing Telegram manager callbacks accept configured
aliases. Persisted gateway **NyxID issuer** checks use the overlap; external
gateway service destinations remain strict and are not redirected or rewritten.

Enable the old frontend's 301 only after the new frontend works. Preserve paths
and queries. If the old frontend hostname also reverse-proxies OAuth/API/callback
traffic, keep those routes as aliases and redirect page routes only; redirecting
an in-flight OAuth POST or signed webhook is unsafe. Finish old browser login
flows before retiring such routes.

## 4. Verify and release clients gradually

**An existing app keeps working until its owner changes it.** Every address
that apps already use keeps announcing `JWT_ISSUER`, and tokens requested there
keep naming it. The new issuer has an address of its own, `ISSUER_URL`, that no
app has used before. An app moves by using that address.

`ISSUER_URL` is one HTTPS origin, for example `https://auth.nyxid.ai`. It serves
the same API as `BASE_URL` and is accepted like an entry of `BASE_URL_ALIASES`.
The server refuses to start if it equals `BASE_URL`, because apps that compare
the issuer with the discovery document they read there would stop working. For
the same reason, never point it at an address that apps already use.

Set it up in this order:

1. Route the new host to the API with a valid certificate. Until step 3 it
   answers like any unknown host.
2. Wait until every server runs a release with `ISSUER_URL`. An older server
   rejects tokens that name the new issuer.
3. Set `ISSUER_URL` on every server. While servers restart, the new address may
   still announce the old issuer, so don't move an app before all have it.
4. Compare `/.well-known/openid-configuration` at every address. Only
   `ISSUER_URL` may name the new issuer.

What each address answers:

| Address used | Discovery, access and ID tokens name | Endpoints in discovery |
|---|---|---|
| `ISSUER_URL` | `ISSUER_URL` | on `ISSUER_URL` |
| `BASE_URL`, `BASE_URL_ALIASES`, unknown hosts | `JWT_ISSUER` | on `BASE_URL` |

The browser authorization endpoint is the same everywhere. The rule covers
access tokens from code exchange, refresh, token exchange, broker bindings and
service-account credentials, and `iss` for an introspected Agent Key.
`/.well-known/oauth-protected-resource` names the matching authorization server.
Refresh tokens and NyxID's own sessions keep `JWT_ISSUER`. A reverse proxy
listed in `TRUSTED_PROXY_IPS` may pass the original host in `X-Forwarded-Host`.
`nyxid_oidc_discovery_requests_total{document,origin}` and the rate-limited
discovery logs show which addresses are in use.

Move one app at a time:

1. Let every service that checks the app's tokens accept both issuers (`iss`)
   and both access audiences (`aud`). The access audience follows the issuer
   when its default equals `JWT_ISSUER`; a distinct audience stays fixed. ID
   tokens keep the client ID as their audience.
2. If the app stores accounts by issuer and subject, let it find existing
   accounts under both issuers first. Otherwise people get new, empty accounts.
   The subject doesn't change.
3. Change the app's issuer or discovery address to `ISSUER_URL`. Consent and
   refresh chains survive, so people stay signed in. Test sign-in, refresh and
   calls to the app's services.
4. Remove the old values only after the app's old tokens expire and no other
   app checked by the same service still needs them.

To go back, restore the old address in the app.

An app that can't change its address can fix its issuer under **Edit → Issuer
in tokens** (`token_issuer`). The choice then applies at every address. The app
must not compare it with a discovery document that names another issuer. If a
saved choice is no longer available, tokens follow the address again and NyxID
warns at most once per client per hour.

To move a service independently, first let it accept both issuers for
`X-NyxID-Identity-Token`. Keep validating the same destination and audience.
Then edit **Issuer in tokens** under **Identity Propagation**
(`identity_token_issuer`). A new catalog service starts with `ISSUER_URL` if it
is set, and existing services keep `JWT_ISSUER`. Check the next signed request. All catalog-backed
connections use the live selection, including WebSocket, node and MCP calls.
Connections without a catalog keep the default. Retire the old name only
after old assertions expire and other senders no longer need it. A service
that also checks OAuth access tokens follows the app steps for those tokens.

To go back for a service, clear its choice (`null`) or select the previous name,
and keep both names accepted until old assertions expire. Before removing
`ISSUER_URL` or reverting to an older release, move every app and service back,
clear their choices, and wait for tokens naming the new issuer to expire, plus
clock skew. Keep all API hosts and signing keys available throughout.

Check both API hosts against the same account and pre-cutover credentials:

- Existing access tokens and refresh rotation, CLI/mobile sessions, assistant
  and MCP sessions, service-account tokens and delegated/relay operations.
- OAuth authorization/code exchange, refresh, introspection, token exchange,
  discovery/JWKS and client-specific ID-token audiences. Check the pinned names
  at the old addresses and the new name at `ISSUER_URL`.
- RFC 8707 requests and DPoP proofs naming the old API, including replay rejection.
- Twilio signed HTTP/WS ingress, Telegram manager readiness, Meta/provider and
  Lago webhook deliveries. Observe status/metadata only; never log credentials.
- Browser sign-in, social callbacks on the old host, CORS preflights, CSRF,
  approval flows, voice and logout. Re-login on the new site is expected.
- Hosted tools and overlays, catalog icons, Aevatar browser authorization and
  persisted gateway entries. Aevatar's accepted public API origins come from
  NyxID's own discovery, not a downstream service's claimed configuration.

Release CLI/plugin defaults and mobile builds separately, then update stored
callback/client URLs where supported. Existing API hostnames must remain live
until their users and integrations have migrated; this server PR does not alter
those defaults, app builds, agent prompts, sitemaps or production configuration.

Mobile builds that embed both production domain sets switch between them with
the global admin flag `mobile:new-domains`, read from `/api/v1/public/config`
on both API hosts at each app launch. See
[mobile/docs/DOMAIN_MIGRATION.md](../mobile/docs/DOMAIN_MIGRATION.md).

For rollback, restore canonical URLs and keep the other origins as aliases on
all replicas. Leave issuer/audience pinned and retain the same keys and data.
Hosted-spec normalization can safely run again in the opposite direction.

## 5. Retire the old issuer and host with overlap

Coordinate issuer/audience changes with external OIDC clients and gateway
consumers: their validators may require an exact issuer. Change `JWT_ISSUER` and
`JWT_AUDIENCE` to the new API only once those consumers support it. Keep the old
API in `BASE_URL_ALIASES`; existing old tokens will still verify while new tokens
use the new values. Client-specific and dedicated relay audiences never change.

Keep the overlap for at least the longest outstanding token lifetime plus clock
skew, and until persisted grants/resources, pending gateway requests and stored
callback URLs have been migrated, completed or reauthorized. Rolling refresh
sessions and long-lived saved configurations make a fixed short delay
insufficient. Old API URLs may still be in client releases or user scripts.

`BASE_URL_ALIASES` couples old URL compatibility with old issuer/audience trust.
Removing an alias retires both: do not remove it just because the last access
token expired. If independent issuer retirement is required while old URLs stay
accepted, design a separate policy first. Finally remove obsolete aliases,
provider redirects and cookie domains, and decommission old API ingress only
when telemetry and client inventory show it is unused. External DNS/redirect
retirement is an operator action, never an automatic server migration.
