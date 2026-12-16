# Browser cookie isolation and staging sign-in

Each deployment issues a host-only `__Host-nyx_session` on its own HTTPS browser origin. A staging login through production verifies an OpenID Connect subject and then opens a staging session with the staging account's roles and absolute expiry. The issuer and relying party keep independent MongoDB databases, signing keys, and session cookies.

## Prepare the browser origins

Set `FRONTEND_URL` to the public HTTPS browser origin, with or without a trailing slash, and keep `BASE_URL` and `JWT_ISSUER` set to the deployment's HTTPS API origin and issuer. Browser sign-in, authorization, return and callback URLs use the same normalized origin. The issuer must serve discovery at its advertised issuer URL. The frontend proxies `/api/`, `/oauth/`, discovery, and the verified node credential acceptance document and assets. Preserve the external authority, including any nondefault port. Overwrite forwarding headers at trusted ingress and audit any cookie rewriting there.

Register GitHub, Google, and Apple web callbacks on the browser origin. Retain the native API callbacks used by installed native clients. Apple web login requires the browser-origin POST callback and Secure transaction cookies with `SameSite=None`. Review cookie, query, Referer, and request-body redaction at the external ingress and analytics layers. The release canary should exercise the complete login, consent, callback, and return path on each browser origin.

Isolated session, MFA and approval cookies are usable only from the configured browser origin. On API reads, middleware checks Origin, then Referer when Origin is absent, and Fetch Metadata; sibling-site and cross-site contexts lose ambient browser credentials even when CORS permits explicit bearer or API-key requests. Cookie-authenticated unsafe methods and WebSocket upgrades require the browser origin and reject disallowed or missing origins with 403. Session-authenticated SSH and voice upgrades also check Origin at the handler boundary. Proxy navigation trusts only the browser origin; without Origin or Referer, it requires explicit Fetch Metadata of `none` or `same-origin`, and rejects missing metadata or `same-site`. Browser authorization, credential acceptance, social callbacks and connector callback/resume navigations remain explicit navigation entry points.

With cookie isolation off, cookie-authenticated WebSocket upgrades require an Origin trusted by the configured browser, API or explicit CSRF origins and aliases. In either mode, Bearer/DPoP-authenticated upgrades keep their explicit credential authority when a native client also carries incidental NyxID cookies: a recognized nonempty Authorization scheme skips the cookie Origin check, and invalid tokens fail authentication without falling back to cookies. An X-API-Key header alone does not skip that check because session cookies take precedence over that header. Session authentication is derived only from the session cookie; first-party JWTs remain access-token authentication even when they reference a browser session.

External service connectors register `{BASE_URL}/api/v1/providers/callback` with providers. Their per-attempt launch proof is `__Host-nyx_connector_<hash>` on `FRONTEND_URL`, with HttpOnly, Secure, Path=/, SameSite=Lax, a ten-minute lifetime and no Domain. GET callbacks on a recognized API host redirect with their exact path and query to the browser origin before callback processing. A form POST without the launch proof stages its provider result and redirects with 303 to `/api/v1/providers/callback/continuation/{id}/resume` on the browser origin. That top-level GET presents Lax cookies, checks the current account, and atomically claims the encrypted result using the launch proof. Browser launches complete directly; CLI and mobile browsers without proof continue to the initiating-user confirmation page. Provider denials retain only normalized protocol errors. Success, denial, account mismatch and invalid legacy callbacks clear the launch cookie. Pending payloads use authenticated v2 envelopes while `CONTEXTUAL_RECORD_WRITES` is off and contextual v3 after activation. Both formats bind the OAuth state, initiating account, provider and continuation ID. `pending_callback.context_version` selects the decoder; absent markers identify the existing v3 format, and version 2 requires `ALLOW_LEGACY_RECORD_READS`. Callback and continuation responses use no-store and no-referrer. The [connector API](API.md#get-apiv1providerscallback) defines continuation confirmation and native return behavior.

On every frontend request carrying legacy `nyx_session`, `nyx_access_token` or `nyx_refresh_token`, responses immediately expire those names on host-only and configured historical domain scopes, including unauthenticated responses. Refresh cleanup covers both `/` and `/api/v1/auth/refresh`. Cookie translation emits one final `__Host-` write per translated name, with the last input write winning, and deduplicates identical legacy tombstones while preserving their SameSite policy. A 401 response to a same-origin logout clears a supplied stale or duplicate isolated session cookie. Completed approvals and all configured SSO callback redirects clear their transaction binding.

Keep the relying party out of the issuer's credentialed CORS, CSRF, frontend alias, and API alias configuration. The browser authorization endpoint is published through both discovery documents. Recognized API-host browser navigations redirect to the browser host before authentication or pushed-request consumption. API token and UserInfo clients continue to use the advertised API endpoints.

## Activate the one-time cutover

1. Inventory effective historical cookie names, domains, paths, flags, and deployed issuance versions independently for each environment. Both cutover procedures require an attested database-to-writer mapping and an identified, authorized retirement scope. Identify every browser writer and its database, including jobs and one-shot commands. If database or writer ownership is unknown or unexpectedly shared, hold activation for a dedicated impact assessment before choosing either procedure. Inspect browser-visible headers and ingress response transformations. Configure trusted tenant ingress to strip historical NyxID authentication cookies as needed while leaving the tenant's own cookies intact.
2. Upgrade every serving replica and verify the frontend proxy. Before the first isolated writer starts in a database, drain all its legacy browser writers: require zero running and zero terminating legacy writer processes, withdrawn service endpoints, and completed in-flight cookie-writing responses. Readiness returning 503 alone proves neither process exit nor endpoint withdrawal. Respect `SHUTDOWN_DRAIN_TIMEOUT_SECS` and the platform's termination grace period; [graceful drain](DEPLOYMENT.md#rolling-deploys-and-graceful-drain) defines request and worker completion. Hold activation if any drain gate remains unmet at the approved window's deadline. Scaling an environment's backend to zero temporarily interrupts its API, OAuth, proxy, WebSocket, MCP, and native requests; unrelated native tokens retain their authority and original expiry.

   When staging and production share a legacy parent cookie domain and have independent databases and writer sets, use the staging-first sequence:

   **Stage A — staging isolation:** Drain legacy staging writers under the same gate. Set `BROWSER_COOKIE_ISOLATION=true`, unset `COOKIE_DOMAIN` and `COOKIE_DOMAIN_ALIASES`, and omit `BROWSER_LEGACY_COOKIE_DOMAINS`. Restore staging replicas and autoscaling. Omitting parent cleanup prevents staging from emitting shared parent-domain tombstones, such as `.nyxid.ai`, while production still uses the legacy parent cookie. Staging's pre-cutover browser sessions require fresh sign-in; the active legacy production cookie survives staging visits, login, refresh, logout, and ordinary staging session expiry with its identity and absolute expiry unchanged. Verify a fresh valid production control login immediately before this stage; the two legacy logins share one cookie slot, so check retirement of the old staging session in a separate browser profile. During this mixed-mode interval, browsers still transmit the legacy production parent cookie on outbound requests to staging and sibling tenants, while isolated staging ignores its authority.

   **Stage B — production isolation:** After staging acceptance, drain all legacy production writers under the same gate. Set `BROWSER_COOKIE_ISOLATION=true`, unset `COOKIE_DOMAIN` and `COOKIE_DOMAIN_ALIASES`, and set `BROWSER_LEGACY_COOKIE_DOMAINS` to the confirmed matching parent domain scopes, such as `.nyxid.ai`. Restore production replicas and autoscaling. Production's pre-cutover browser sessions require fresh sign-in; existing isolated staging sessions retain their exact cookies, identities, and absolute expiries.

   **Stage C — staging cleanup:** After production acceptance, roll a cleanup-only update adding the same `BROWSER_LEGACY_COOKIE_DOMAINS` scopes to already-isolated staging replicas. Preserve the existing replica and autoscaling configuration through the rolling update. No additional legacy-writer drain or browser session reset is required; both environments' isolated sessions retain their exact cookies, identities, and absolute expiries. Dormant browsers revisiting staging also receive parent-domain cleanup.

   For a known, attested topology and authorized retirement scope, use a coordinated simultaneous cutover when mixed-mode legacy cookie transit is unacceptable or staged validation is unsuitable. Drain the complete legacy writer set in both environments before starting any isolated writer, enable `BROWSER_COOKIE_ISOLATION=true` in both, unset both broad domain settings, configure matching `BROWSER_LEGACY_COOKIE_DOMAINS` scopes on both, and restore each environment's replicas and autoscaling. Cookie isolation can be activated independently of the staging SSO client.

   `BROWSER_LEGACY_COOKIE_DOMAINS` accepts only suffixes of the deployment's `FRONTEND_URL` host. Historical cookies on another suffix, such as `.chrono-ai.fun` for `https://nyxid.ai`, require separate cleanup at the legacy host's edge or origin, or evidenced expiry. Fresh host-only credentials are not delivered ambiently to sibling tenants. A dormant legacy profile can still send stale cookie bytes on its first tenant request after server-side cutover, until it revisits a cleanup-enabled origin or those cookies expire. Trusted ingress stripping protects the receiving tenant service; historical JavaScript-readable cookies require browser cleanup or expiry before their JavaScript visibility ends.
3. On first activation the backend persists the cutover timestamp in `browser_auth_migrations` and replaces older session digests with a nonmatching value. The new browser hash namespace only accepts sessions created by isolated-cookie writers. Sign in again to receive a new cookie. Clearing an old cookie is browser cleanup. The durable marker and digest retirement enforce the cutoff on the server.
4. In each environment, use deployed issuance versions and settings to identify bearer or refresh token cohorts exposed through broadly scoped cookies, including session-linked and sid-less refresh tokens and their refresh successors. Establish their maximum remaining lifetime. Revoke only identified exposed cohorts with remaining authority through scoped account/session security actions, and notify affected users. Confirm those tokens are unusable or have passed their evidenced lifetime; commit age and current TTL alone do not establish this. Preserve unrelated CLI and mobile grants: session digest retirement keeps their authority and expiry intact.

Browser cookie isolation remains enabled on a cutover database when the environment flag is removed, including after a full process restart with a configured issuer or relying party. Startup reads the durable marker before validating the effective configuration. A fresh database requires explicit opt-in for either SSO role, and startup validates the HTTPS and cookie configuration before persisting a new marker. Keep the migration marker and all compatible browser routing in place during rollback. Loopback development uses the existing unprefixed cookie mode with an uncut database.

Before a marker is persisted, a safe abort stops any activation attempt, verifies the marker remains absent, and restores the compatible pre-cutover configuration, replicas, and autoscaling. An uncertain activation outcome requires marker readback before choosing recovery. Once a cutover marker is persisted, recovery proceeds forward with compatible isolated writers and browser routing. Never reintroduce legacy writers against that database or delete its cutover marker.

## Configure the restricted issuer client

Generate a random UUID for the registration and a random 32-byte secret. In the issuer environment set `SSO_RESTRICTED_CLIENT_ID` to that UUID. Inject the secret into the one-time provisioning command as `SSO_PROVISION_CLIENT_SECRET`, along with `SSO_PROVISION_REDIRECT_URI` set to the exact relying-party browser origin followed by `/api/v1/auth/browser-sso/callback`.

```sh
nyxid-server browser-sso-client
```

The runtime issuer only needs the client ID. Provisioning stores a secret hash in a dedicated registration collection. Running the same setup again preserves the registration revision. Changing the callback or credential invalidates existing codes and grants for that client. Regular app management and dynamic client registration use a separate collection. The restricted client can redeem an authorization code with PKCE S256 for subject-only OpenID Connect tokens. It cannot use refresh, token exchange, resources, or API scopes. The provider supports default, `none`, and `consent` prompts. The opaque access token is accepted only by the dedicated subject-only UserInfo path.

Browser cutover and the associated SSO startup initialization run only on serving startup, after draining older browser writers. Maintenance commands (`cleanup-orphans`, including `--dry-run`, `telemetry-erasure`, and `--promote-admin`) resolve and validate the effective cookie configuration without activating cutover or retiring browser sessions. The client and enrollment provisioning commands also preserve browser sessions; enrollment prepares its required indexes. Both provisioning commands release their own initialization marker on either operation outcome.

The approved production consent's exact protected identity and revision bind the code and resulting grant. Issuance and redemption transactionally fence the live consent, registration, person and source session; definite transaction conflicts use bounded retries, while uncertain commits retry only that commit. UserInfo and grant status require the same unexpired consent to retain `openid`. Disconnecting the staging entry in production's connected-app management revokes that consent. Regranting never revives old codes or grants, and legacy unbound records fail closed. Ordinary production logout or session expiry preserves the independent staging grant; consent expiry and revocation invalidate it within the relying party's bounded positive-status window.

## Configure the relying party

Set all four values via the relying-party deployment environment.

| Setting | Value |
| --- | --- |
| `SSO_UPSTREAM_ISSUER` | Exact case-sensitive upstream issuer as returned by discovery |
| `SSO_UPSTREAM_BROWSER_ORIGIN` | Upstream HTTPS origin that holds the browser cookie |
| `SSO_CLIENT_ID` | UUID of the issuer's restricted client |
| `SSO_CLIENT_SECRET` | Secret from deployment secret injection |
| `SSO_STATUS_MAX_AGE_SECS` | Optional maximum positive status age, 1–300 seconds with a 300-second default |
| `SSO_UPSTREAM_CA_FILE` | Optional private CA PEM bundle. The relying party also verifies TLS hostname and certificate validity. |

Use the verified upstream account UUID and the UUID of an existing active staging person. Confirm both independently of email, and assign the staging person's roles locally.

```sh
nyxid-server browser-sso-enroll --subject "$UPSTREAM_SUBJECT" --user "$STAGING_PERSON"
nyxid-server browser-sso-enroll --subject "$UPSTREAM_SUBJECT" --user "$STAGING_PERSON" --remove
```

Removal invalidates the enrolled identity immediately for staging requests. A later enrollment establishes a fresh binding. Upstream MFA does not satisfy local MFA. The pilot allows audited synchronous reads through federated sessions. Direct staging sign-in at `/login?direct=true&enable_email=true` supplies the ordinary staging session needed for other operations.

Enrollment links, issuer codes and grants follow the [personal-erasure and export contract](security/PERSONAL_ERASURE_INVENTORY.md#browser-sso-data). Staging role and administrator decisions use the enrolled staging person only; upstream identity assertions supply no local roles.

Normal logout and expiration affect only the local session. Issuer account disablement, administrative session revocation, and security revocation of an individual source device invalidate issued grants, including after source session cleanup. After the cache interval, the relying party requires fresh status and suspends affected access if the issuer is unreachable. The session retains its original absolute expiry and can resume on a valid status response.

## Tenant integration

Use the browser authorization endpoint returned by discovery. The SDK's `authorizationUrl` option accepts that endpoint independently of the `baseUrl` used to exchange tokens. Existing API-based SDKs follow the browser navigation redirect.

Call `openTenantLoginPopup("/auth/start")` directly from the sign-in click. The path is a same-origin tenant endpoint. Record the optional `nyxid_popup_attempt` in the tenant's one-time server-side state with the exact callback and PKCE verifier. Redeem the authorization code on the tenant backend, create the tenant session, and redirect to a clean tenant page. On that page, call `notifyTenantLoginPopup(attempt)` with the validated attempt. The parent tab checks its own tenant session when the completion promise resolves. For a blocked popup, display a button that calls the returned `redirect()`. A closed popup cancels the sign-in UI. Keep popup communication limited to completion, and retain NyxID's frame protections.

## Rollback

Remove the relying-party settings to disable new starts, callbacks, and existing federated session admission. Disable the registration using the issuer-side `nyxid-server browser-sso-client --disable` and remove `SSO_RESTRICTED_CLIENT_ID` from all issuer replicas. Revoke or rotate the secret in the relying-party deployment. For a later reactivation, provision the new secret before enabling the two roles. Outstanding transactions and assertions expire independently. Keep the host-only cutover active while repairing browser route or social callback issues.

## Isolated verification

Build the backend binary, frontend, and OAuth SDK. Run the fixture using a disposable local MongoDB replica set, Docker nginx, and Chromium. Concurrent backend fault-injection tests use a separate MongoDB instance because failpoints affect every database on that server. The fixture generates synthetic identities, separate signing keys, a local certificate, and an apex and sibling browser origin under `.test`.

```sh
cargo build -p nyxid --bin nyxid-server
npm --prefix frontend run build
npm --prefix sdk run build
NYXID_TEST_DATABASE_URL='mongodb://127.0.0.1:27017/?replicaSet=rs0' \
  node frontend/scripts/browser-sso-fixture.mjs
```

Use `NYXID_SSO_DOCKER_CONTEXT` for an alternate local Docker context and `NYXID_CHROME_EXECUTABLE` for an installed Chrome. Set `NYXID_SSO_FIXTURE_SITE` to a second disposable `.test` site and `NYXID_SSO_FRONTEND_TRAILING_SLASH=true` to repeat the configuration-portability run with slash-terminated frontend configuration. The fixture verifies full binary restarts with the isolation flag removed, fresh-DB configuration refusal, provisioning without cutover, and automatic server-side tenant expiry while the other hosts retain their exact sessions. The test-only Apple callback regression uses a trusted local TLS provider and synthetic signed assertions through the full POST callback and session routes on two browser hosts. The acceptance list also includes the deployed social applications, native clients, device approval, managed WhatsApp, and verified credential acceptance. Use isolated accounts and repeat the relevant provider-specific checks before each environment's cutover.
