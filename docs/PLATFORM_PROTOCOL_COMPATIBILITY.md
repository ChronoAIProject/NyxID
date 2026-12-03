# Platform protocol compatibility evidence

The reference revision is `dbda4e328967970708cd64b334b1f95b2aea24eb`. The table tracks entry-point comparisons for the 11 surfaces in [#2830]. [#2831] owns the shared replay fixtures and comparator. [#2846] tracks cross-version handoffs and rollback evidence. “Pending” means this matrix has no recorded paired run for that row.

| Entry points | Implementation dependencies | Comparison and handoff to verify | Recorded result |
| --- | --- | --- | --- |
| Channel list, proactive send and reply | [#2832] | Compare direct messages, public posts and wildcard reply targets across all three entry points. Register the test adapter with two target capabilities. Compare authorization, sends, attachment rejection and list reads. | Pending |
| Inbound channel events, text and receipts | [#2833], [#2834] | Replay duplicate events, expired claims and partially sent multipart replies. Compare claim namespace and TTL, text boundaries, accepted message IDs and final receipts when the other version resumes. | Pending |
| Channel registration and clients | [#2835] | Run the existing CLI registration and update commands with the same environment. Compare request order, omitted and cleared fields, output and exit status. Compare the web phone forms' submitted JSON. | Pending |
| LLM discovery, translation and execution | [#2836], [#2837] | Compare both service insertion orders for a provider with zero, one or two connections. Capture exact bytes from each public LLM entry for absent, false and true `include_usage`. Compare stream termination and metering. | Pending |
| Hosted OAuth and node credentials | [#2838] | Exercise both server credential stores independently using top-level and nested token responses, rate limits and late competing refreshes. Compare final credential state and the node request encoding. | Pending |
| Social login and mobile clients | [#2839] | Compare browser callback cookies, redirects and native provider exchanges. Exercise old-to-new and new-to-old handoff, MFA and unsupported mobile providers. Record observed coverage below. | Focused mobile checks passed on the reference and integrated candidate. The paired successful provider login and persistence comparison is pending. |
| SMS and telephone calls | [#2840], [#2841] | Compare each carrier's authorized request, segment count and sends. Resume an existing call on the other version after restart. Replay late callbacks and compare frozen usage, reservations and settlement. | Pending |
| Realtime voice | [#2842] | Exercise SDP success and rejection, undelivered WebSocket setup, lease transfer, disconnect and Stop. Compare transport events, accepted work and settlement after a repeated usage event. | Pending |
| MCP tools, attachments and resources | [#2843] | Compare discovery and execution for second connections, custom overrides, unpublished operations, attachment writes and resource source checks. Compare schema, upstream calls, receipts and audit events. | Pending |
| HTTP proxy, credential injection and nodes | [#2844] | Exercise direct and node routes with supported and rejected protocols. Compare outbound bytes, verified signatures, node frames, receipts and settlement when a node disconnects after send. | Pending |
| Notifications and mobile push | [#2845] | Exercise ordinary and silent push, APNs topic selection, unknown devices, empty tokens and a partially successful fan-out. Compare delivery count, cleanup and persisted device state. | Pending |


## Social login evidence

### December 3, 2026 verification for [#2994]

| Revision | Evidence |
| --- | --- |
| Reference `dbda4e328967970708cd64b334b1f95b2aea24eb` | 70 focused mobile tests passed in each of two runs. |
| PR head `dd820ccd467505bbbc0a21a80080a46030303cd8` merged into `dev` at `4bdf8483edc77a3f0a3b3f4f3db1c4d2f67ccc14` | 71 focused mobile tests passed on GitHub's merge commit `2a4ed823dc31ff350d664d99ff0ef7a15634876c`. |
| Same PR head merged into `dev` at `8da0250bb31d1066706bfae0ed349b8c29b3661a` | 71 focused mobile tests passed on local merge tree `0bb366fe8884ffadab12ca1df8f7364681659f6e`. |

The recorded runs used Node 25.9.0 and reused the installed mobile
dependencies from a separate checkout. Set `NYXID_MOBILE_TEST_DEPS` to the
absolute path of that checkout's `mobile/node_modules`.

```sh
cd mobile
NODE_PATH="$NYXID_MOBILE_TEST_DEPS" \
node --import "$NYXID_MOBILE_TEST_DEPS/tsx/dist/loader.mjs" --test \
  src/features/auth/{AuthHomeScreen,socialCallback,publicAuthConfig}.test.ts \
  src/lib/api/publicAuthApi.test.ts
```

The early integrated candidate build reached `nyxid-server` compilation with
`CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 cargo build --locked -p nyxid --bin nyxid-server -j 4`.
The build was stopped when the local shared volume had 132 MiB available and
14 GiB of swap was in use. A disposable loopback MongoDB 8.0.28 replica set was
initialized. The paired provider login scenarios remain unverified. PR CI runs
`45847536245` and `45781799293` offered no backend binary. The historical
Linux image config did not declare its source revision. Use the reference
source commit for the next paired run. Full frontend validation is delegated
to GitHub CI.

The two source revisions support the S256 mobile-code start endpoint. With
[auth hardening #3017], the integrated candidate returns
`social_auth_update_required` from the legacy mobile start. To compare the
supported cancellation flow, start both revisions on the indicated loopback
ports using the same disposable database and callback origin.

```sh
python3 scripts/test-social-login-mixed-binaries.py --mobile-pkce 29142 29141
```

The Python replay passed its legacy and PKCE paths against two local HTTP stub
servers. It checks authorization redirects, cookie headers and Apple POST,
then cancels each app attempt through the opposite server and checks that the
state cannot be consumed twice. The browser requests supply cookies explicitly.
The no-flag command remains available for two servers that support the legacy
start.

To replay the existing provider fixture, use a disposable MongoDB 8 replica set
as described in [CONTRIBUTING.md](../CONTRIBUTING.md#testing). In a detached
reference checkout only, copy
`backend/src/services/social_token_exchange_service/tests/provider_paths.rs`
from the PR and add `mod provider_paths;` inside the reference service's
`#[cfg(test)] mod tests`. Run the same filter twice on that reference and once
on the integrated candidate, using fresh fixture data each time:

```sh
NYXID_TEST_DATABASE_URL='mongodb://127.0.0.1:42994/?replicaSet=social2994&directConnection=true' \
RUST_MIN_STACK=8388608 cargo test --locked -p nyxid --bin nyxid-server \
  provider_paths_through_oauth_token -- --test-threads=1
```

The fixture uses loopback TLS provider responses and synthetic credentials.
The remaining acceptance work is paired provider HTTP and MongoDB command
comparison, durable account binding, invitation and audit checks, completion
of MFA and mobile code redemption, successful social-session handoff in both
directions, and actual browser delivery of cookies during the Apple cross-site
form POST.

### November 26 historical evidence

On 2026-11-26 the reference server was the published Linux 0.78.0 image at
`sha256:7a46e884d2e45361f4fe6649b6587b07dba24f5227b445932cb62a6d3c8507df`.
The candidate was built from this change on `c03a6637dcfa`. Both served their
normal HTTP routes with the same disposable MongoDB replica set, callback origin,
JWT keys and local test provider configuration.

- Run `python3 scripts/test-social-login-mixed-binaries.py 29142 29141` with
  the reference and candidate listening on those loopback ports. Google,
  GitHub and Apple produced matching authorization redirects and cookie
  attributes. Browser cancellation used GET for Google and GitHub and
  form POST for Apple. Each version accepted a mobile flow created by the
  other, returned the expected cancellation URI, and refused a second
  consumption. A replay of the six mobile starts recorded six inserts and
  twelve consumption attempts in MongoDB, with zero flow records left.
- Each version returned HTTP 400 with the same provider-specific
  `invalid_request` for the wrong proof type at `POST /oauth/token`.
- The candidate's `provider_paths_through_oauth_token` route test used local TLS
  provider fixtures and a real MongoDB replica set. For each provider a first
  sign-in created one account and session. A returning user reused that account
  and received a second session. With mobile MFA required, the next exchange
  returned HTTP 400 with error code 2002 and a challenge. The session count
  stayed at two. The test also checked the expected JWKS fetches and GitHub
  application check, profile and verified email calls in order.
- For the session handoff, each version registered a synthetic user with a
  test invitation. A browser login cookie opened the same account through
  `GET /api/v1/users/me` on the other version. A mobile email login's bearer
  token also opened that account on the other version, whose `POST /api/v1/auth/refresh`
  issued a successor accepted by the original version. Both directions passed.
- On an iPhone 14 Pro simulator running iOS 26.3, an out-of-order API fixture
  containing an unknown provider produced the Google, GitHub and Apple buttons
  in that order. Each button opened its own system authentication session with
  the mobile callback URI. Cancelling returned to the sign-in screen, and a
  subsequent tap issued a new request.


## Reproducing a comparison

1. Record both Git revisions, client and dependency versions, the fixture or seed, and the exact invocation. Run through the public entry point against an isolated upstream and the same initial database snapshot. First replay the reference revision twice to establish reproducibility.
2. Compare the externally visible response, ordered upstream requests, MongoDB commands and final state, and audit, billing and receipt records. For random cryptographic fields compare their verification results, counts and associations. Record each difference and which scenarios the run covered.
3. For a handoff, let one version create the record or acquire the claim and the other resume it in the same database. Repeat from a fresh seed in reverse order. Record completion, duplicate effects and rollback results in the owning issue. Link the fixture, exact commands and evidence to the row.

[#2830]: https://github.com/ChronoAIProject/NyxID/issues/2830
[#2831]: https://github.com/ChronoAIProject/NyxID/issues/2831
[#2832]: https://github.com/ChronoAIProject/NyxID/issues/2832
[#2833]: https://github.com/ChronoAIProject/NyxID/issues/2833
[#2834]: https://github.com/ChronoAIProject/NyxID/issues/2834
[#2835]: https://github.com/ChronoAIProject/NyxID/issues/2835
[#2836]: https://github.com/ChronoAIProject/NyxID/issues/2836
[#2837]: https://github.com/ChronoAIProject/NyxID/issues/2837
[#2838]: https://github.com/ChronoAIProject/NyxID/issues/2838
[#2839]: https://github.com/ChronoAIProject/NyxID/issues/2839
[#2994]: https://github.com/ChronoAIProject/NyxID/pull/2994
[auth hardening #3017]: https://github.com/ChronoAIProject/NyxID/pull/3017
[#2840]: https://github.com/ChronoAIProject/NyxID/issues/2840
[#2841]: https://github.com/ChronoAIProject/NyxID/issues/2841
[#2842]: https://github.com/ChronoAIProject/NyxID/issues/2842
[#2843]: https://github.com/ChronoAIProject/NyxID/issues/2843
[#2844]: https://github.com/ChronoAIProject/NyxID/issues/2844
[#2845]: https://github.com/ChronoAIProject/NyxID/issues/2845
[#2846]: https://github.com/ChronoAIProject/NyxID/issues/2846
