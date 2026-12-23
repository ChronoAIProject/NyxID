# NyxID Mobile

The native workspace for the [NyxID](../) auth/SSO platform, built around persisted assistant conversations, service connections, agents, and approvals. It uses the existing NyxID backend and retains the mobile QR login, push notification, and secure session flows.

### Studio and developer management

**Settings → Open Studio** opens the configured NyxID website at `/dashboard`. The website uses its own signed-in session. Sign in there with the same account to manage the resources you use on mobile.

| Task | Where to continue in Studio | Access |
| --- | --- | --- |
| Manage Agent Keys | **AI Services → Agent Keys** (`/keys?tab=nyxid`). Mobile also supports creating and selecting an eligible key during its device or terminal sign-in flow. | Studio shows the keys the current account can access and enforces owner permissions for changes. |
| Manage Service Pools | **AI Services → Service Pools** (`/keys?tab=pools`). | Web selects the personal or organization scope and enforces pool permissions. |
| Browse or manage Tools | **Tools** (`/tools`). Authorized managers can open **Admin → Tools** (`/admin/tools`). | The directory follows tool visibility. Management requires platform admin or the Tools Manager capability and the applicable tool permissions. |
| Manage credential nodes | **Nodes** (`/nodes`), then select the node. | Node visibility follows the signed-in account and its organization access. Credential changes require management authority over that node. Mobile **Machines** handles machine workflows. |
| Manage personal OAuth apps | **Developer Apps** (`/developer/apps`). | The personal page manages the current account's apps. |
| Manage organization OAuth apps or service accounts | From mobile, open **Settings → Account & security → Organizations**, choose the organization, then select **Developer Apps** or **Service Accounts**. The corresponding Web routes are `/orgs/<id>?tab=developer-apps` and `/orgs/<id>?tab=service-accounts`. | Active owner or admin for that organization. The mobile app reloads membership before opening either page. Web independently checks its current session and enforces object-level restrictions. |
| Open platform administration | Follow the **Admin** entries visible in Studio. | Platform operator provides read access and platform admin provides write access. Individual capabilities can grant scoped access such as Usage, Feature Flags or Tools. |

On return from Studio, mobile invalidates its organization and machine inventory caches for the active account. On return from an organization developer page, mobile reloads membership and refreshes cached workspace permissions. The resulting role controls which organization actions are visible. The original access and change results are available in the Web page.

The first Web-to-RN increment and remaining migration work are documented in [RN Web parity scope](docs/RN_WEB_PARITY.md).

[Native integration](docs/NATIVE_INTEGRATION.md) documents OAuth recovery, push, link associations, the certificate-mode SSH terminal, external owners and physical-device verification.

## What it does

- **Chats with NyxBot and specialists.** Open saved conversations, receive streaming responses, review scoped confirmations, stop work, and recover history after a connection interruption.
- **Connects services.** Browse the catalog, connect supported API-key, token-exchange, OAuth, or platform-key services, and manage existing connections under the server's permissions.
- **Opens SSH terminals.** Active certificate-mode SSH connections use an offline xterm renderer and an authenticated native socket through a bound credential node. No token enters the WebView.
- **Manages agents.** Create personal specialists, edit authorized profiles and grants, manage memory, and open agent conversations.
- **Reviews approvals.** Receive push notifications, scan login QR codes, inspect the server's tool arguments and expiry, approve or deny requests, and revoke granted permissions.
- **Customizes chat appearance.** Settings → Display offers Gray, Lavender, and Graphite bubbles, each with a light and a dark version, with live previews of both. The choice is saved on the device and applies to individual, specialist, and group chats, including messages being sent. User bubbles share three 18pt corners and a 4pt bottom-right corner.
- **Manages account security.** Edit profile information, revoke sessions, set up TOTP, and sign in with a password and authenticator code.
- **Stays signed in securely.** Tokens persist in OS-secure storage through `expo-secure-store`; refresh and account changes fence stale responses and queued credential writes.

- **Preserves MFA assurance.**

  - Password MFA always requires a TOTP or single-use recovery code. Server social challenges last five minutes and stay in memory until verification.
  - `auth:mobile-mfa` defaults off and resolves for the person, including live org overrides, at social sign-in. While off, a social first-factor holder can sign in without an MFA code.
  - Legacy and mobile-exempt sessions keep working until expiry; enabling the flag preserves existing exemptions.
  - Device/app identity and Agent Key approvals, and login-code minting, require verified authority. Error 2003 preserves the session.
  - With the flag enabled in `/users/me.capabilities.enabled_features`, the app offers authenticator/recovery step-up and retries after verification. Otherwise it directs the user to the NyxID website to verify and approve or create a login code. Missing old-backend capabilities means off. No automatic approvals.

## Tech stack

| | |
| --- | --- |
| Framework | Expo SDK 55 + React Native 0.83 |
| Language | TypeScript (strict, `noUncheckedIndexedAccess`) |
| State | TanStack Query, React Context, and Zustand for assistant drafts |
| Storage | `expo-secure-store` (tokens), AsyncStorage (preferences) |
| Push | `expo-notifications` (APNs on iOS, FCM on Android) |
| Telemetry | PostHog (opt-in, configurable per profile) |
| Build | Direct `xcodebuild` / `gradle` (no EAS) |
| Submit | `xcrun altool` / Google Play Developer API |

## Quick start

```bash
cd mobile
pnpm install
cp .env.example .env.prod         # or .env.dev, or both
# fill in the values (see "Environment" below)
pnpm start                        # Metro for local dev
```

Native run for local development:

```bash
pnpm ios                          # APP_ENV=dev
pnpm android                      # APP_ENV=dev
```

Android local debug (emulator/device, API URLs): see [docs/ANDROID_DEBUG.md](docs/ANDROID_DEBUG.md).

App Store review checklist: [docs/APP_STORE_REVIEW_CHECKLIST.md](docs/APP_STORE_REVIEW_CHECKLIST.md).

## Review unused runtime dependencies

On pull requests affecting mobile, the **Mobile** CI job compares Knip findings
for the checked-out app with the PR base commit. The job summary lists only
newly unused direct dependencies in `mobile/package.json`. Warnings and scan
failures are advisory. The scan never removes packages.

From the repository root, install the locked dependencies and run the same
comparison against a locally available base. To reproduce CI, replace
`origin/dev` with the exact base SHA in the job summary.

```sh
pnpm --dir mobile install --frozen-lockfile
pnpm --dir mobile check:unused origin/dev
```

Both scans use the installed toolchain and `mobile/knip.json`. They follow the
production imports from `index.ts` and skip loading the environment-dependent
Expo and Metro configs. Before removing a candidate, check `app.config.ts`,
Expo config plugins, iOS and Android sources, autolinking, generated assets
and dynamic imports. Verify the affected feature on both platforms.

Keep exceptions package-specific and document their use here. The iOS
development build links `expo-dev-client` through CocoaPods (`ios/Podfile.lock`).
`scripts/generate-terminal-assets.js` reads `@xterm/xterm` and `@xterm/addon-fit`
to generate the SSH terminal assets.

For any claimed size saving, compare estimated first-download sizes on the
same device using comparable release builds.

## Environment

`.env.example` is the source of truth for what config the build expects. Copy it to `.env.dev`, `.env.prod`, or both. Values in `.env.local` override either profile (for machine-specific tweaks).

### Per-profile vars (`DEV_*` / `PROD_*`)

Each field except the Firebase file path and Android App Links opt-in falls back to the other profile if its primary is empty. Both empty for the canonical signal (`*_API_BASE_URL`) aborts the build. Firebase paths and the App Links opt-in stay profile-local. When `DEV_GOOGLE_SERVICES_FILE` is omitted, an existing `./google-services.json` is reused only if it contains the resolved dev Android package; an explicit empty value disables dev FCM. Firebase validation runs during Android native generation, so iOS builds do not require an Android Firebase file.

| Variable | Required | Purpose |
| --- | --- | --- |
| `*_API_BASE_URL` | yes (one of dev/prod) | Backend URL — canonical "profile populated" signal |
| `*_FRONTEND_URL` | for web QR login / waitlist | Trusted frontend origin that creates login QR codes |
| `*_IOS_BUNDLE_ID` | yes (one of dev/prod) | iOS bundle identifier (reverse-DNS) |
| `*_ANDROID_PACKAGE` | yes (one of dev/prod) | Android application id |
| `*_GOOGLE_SERVICES_FILE` | optional for dev; default for prod | Profile-specific Firebase JSON matching `*_ANDROID_PACKAGE`. Omitted dev paths reuse a matching `./google-services.json`; an explicit empty dev path disables FCM. Omitted or empty prod paths use `./google-services.json`. |
| `*_APPLE_ASC_APP_ID` | only for submit | Numeric ASC App ID |
| `*_IOS_BUILD_NUMBER` | for release builds | `CFBundleVersion` — bump per release |
| `*_ANDROID_VERSION_CODE` | for release builds | Android `versionCode` — bump per release |
| `*_UNIVERSAL_LINK_HOST` | optional | iOS `associatedDomains` + Android intent filter |
| `*_UNIVERSAL_LINK_PATH_PREFIX` | optional | Android intent-filter path |
| `*_ANDROID_HTTPS_APP_LINKS` | optional, default false | Profile-local HTTPS App Links opt-in for the selected API-only or API-plus-frontend host set. Enable only after every selected host serves valid Asset Links; see the native integration runbook. |
| `*_LEGAL_BASE_URL` | for Privacy / Terms screens | Origin serving `/legal/{privacy,terms}.md` — same files the web dashboard renders. Empty = legal screens show an error. |
| `*_ALLOWED_EMAILS` | optional | Comma-separated allowlist; empty = allow all signed-in users |
| `*_TELEMETRY_DSN` / `*_TELEMETRY_HOST` / `*_SHARE_ANALYTICS` | optional | PostHog |

### Production domain migration

Production builds embed the existing `PROD_API_BASE_URL`, `PROD_FRONTEND_URL` and `PROD_LEGAL_BASE_URL` plus an optional second set, `PROD_NEW_API_BASE_URL`, `PROD_NEW_FRONTEND_URL` and `PROD_NEW_LEGAL_BASE_URL` (all three HTTPS URLs or none). The NyxID admin feature flag `mobile:new-domains` (global only, default off) selects the set at every launch: before the app renders, it asks both API hosts' `/public/config` and applies the flag, falling back to the last saved answer, then the original domains, within 5 seconds. If the chosen host is unreachable at launch and the other host answered, that launch uses the reachable set (the saved choice still follows the flag). Switching the flag needs no rebuild; users restart or reload the app.

QR login, iOS associated domains and React Navigation accept both embedded sets. The existing `PROD_UNIVERSAL_LINK_HOST` and `PROD_UNIVERSAL_LINK_PATH_PREFIX` stay unchanged. App identifiers, signing and version numbers keep using the existing variables. See [Domain migration](docs/DOMAIN_MIGRATION.md) for the selection rules, backend requirements, rollout and rollback.

The active API URL lives in `src/lib/domains.ts`; HTTP requests, token refresh and social login use `buildApiUrl(path)` from `src/lib/api/baseUrl.ts`. The resolver trims surrounding whitespace and trailing slashes and supports the legacy `/mobile` suffix. Missing configuration raises an error before an API request.

### App identity (single value, defaults if unset)

| Variable | Default | |
| --- | --- | --- |
| `APP_NAME` | `NyxID Mobile` | Home-screen display name |
| `APP_SLUG` | `nyxid-mobile` | Expo project slug |
| `APP_SCHEME` | `nyxid` | Custom URL scheme for deep links |
| `APP_VERSION` | `1.0.4` | Marketing version (`CFBundleShortVersionString`) |

### Apple submit credentials (account-wide)

```
APPLE_ID                             your Apple Developer account email
APPLE_TEAM_ID                        10 chars uppercase+digits
ASC_API_KEY_ID                       10-char key ID from ASC Integrations
ASC_API_KEY_ISSUER_ID                UUID, same screen
mobile/credentials/asc-api-key.p8    the .p8 file Apple gave you (one-time download)
```

### Android signing + submit credentials

```
ANDROID_KEYSTORE_PATH                default: ./credentials/release.keystore
ANDROID_KEYSTORE_PASSWORD
ANDROID_KEY_ALIAS
ANDROID_KEY_PASSWORD

mobile/credentials/release.keystore           your release signing keystore (generate once with keytool)
mobile/credentials/play-service-account.json  Play Console → API access → service account → JSON download
```

## Build & deploy

For GitHub Actions secrets with builds and signing on the dedicated Mac, see
[Local release runner](docs/LOCAL_RELEASE_RUNNER.md). That manual workflow uses
the durable local queue and an organisation runner group restricted to the
selected release workflow on `dev`.

| Command | What it does |
| --- | --- |
| `pnpm build:ios` / `pnpm build:android` | Build a release `.ipa` / `.aab` for the **prod** profile |
| `pnpm build:ios:dev` / `pnpm build:android:dev` | Same but for the **dev** profile |
| `pnpm android` | Clean-prebuild and install the **dev** Android profile (clears stale prod Firebase native files) |
| `pnpm build:prod` | Both platforms (iOS then Android), prod |
| `pnpm build:dev` | Both platforms, dev |
| `pnpm submit:ios` | Upload the most recent `.ipa` to App Store Connect → TestFlight |
| `pnpm submit:android` | Upload the most recent `.aab` to Play Console → Internal testing track |
| `pnpm submit:prod` | Both submits in sequence |
| `pnpm release:ios` | `build:ios && submit:ios` |
| `pnpm release:android` | `build:android && submit:android` |
| `pnpm release:prod` | Full release for both platforms |
| `pnpm bump:ios` / `pnpm bump:android` / `pnpm bump:both` | Increment `PROD_*_BUILD_NUMBER` / `_VERSION_CODE` in `.env.prod` |
| `pnpm clean:ios` / `pnpm clean:android` | Wipe build state for one platform |
| `pnpm clean:caches` | Wipe `.expo/` and this project's Xcode DerivedData |
| `pnpm clean` | All clean targets (not `node_modules`) |
| `pnpm clean:full` | All clean targets including `node_modules` |

iOS uploads land in **TestFlight** (ASC routes all uploads here first — automatic). Android uploads land in **Internal testing** (TestFlight equivalent: up to 100 testers, no Play review). Production publication for either is a manual web-UI step from there — this pipeline never auto-publishes.

The local iOS release commands above require macOS, Xcode and CocoaPods. GitHub provides the build machines for the QA workflow below.

### Give testers a signed build

The mobile release owner coordinates hosted QA deliveries, signing identities and tester access. Before the first run, record the contacts for the release, the Android signing key, Apple signing and the TestFlight group in the team's release record. A repository administrator manages the protected GitHub environment. Hosted Android delivers a dedicated ARM64 APK. The local Android commands above deliver an AAB to Play Internal testing. Hosted iOS uses the same `build:ios` and `submit-ios.js` tools as local releases, with the QA bundle ID and endpoints.

1. Once the workflow is on the default branch, open **Actions → Mobile QA → Run workflow**. Select the default branch (`dev`) and leave the platform set to `both` to deliver Android and iOS together. Enter a numeric `build_number` higher than the last one used on each selected platform. Put the user path in `test_focus`, for example “Open a saved chat, send a photo, then reopen it from history.”
2. Open the run's **Summary**. One table shows the Android and iOS results with their version, build number, commit, application ID, API origin, package size, budget, change and tester link. The size comes from the signed APK published by the GitHub Linux runner and the signed IPA submitted to Apple by the GitHub macOS runner. Size records are retained for up to 90 days. The first delivery establishes a baseline for that package type, application ID and API origin.
3. **Android** testers sign in to GitHub, download the ARM64 APK from the summary and open it on their device. GitHub stores the APK in the run's **Artifacts** for up to 14 days. An earlier QA installation can be updated in place when the package ID and signing key match.
4. **iOS** testers open the TestFlight invitation in the summary and install the listed version and build once it is available to their group. The runner exports the IPA into temporary storage and uploads it to App Store Connect. Apple distributes the processed build through TestFlight. App Store Connect provides the estimated download and install sizes per device. [View build metadata and sizes](https://developer.apple.com/help/app-store-connect/manage-builds/view-builds-and-metadata/)

The summary, test instructions and TestFlight invitation are public in this repository. Signed-in GitHub users with repository read access can download the APK. Choose a QA backend and external group enrollment criteria suitable for that audience.

Before the first delivery, a repository administrator must configure **Settings → Environments → mobile-qa** and restrict its deployment branches to the default branch. Store the following values in that environment.

| Platform | Variables | Secrets |
| --- | --- | --- |
| Both | `QA_API_URL` (device-accessible HTTPS API base including its path), `QA_FRONTEND_URL` (HTTPS frontend origin). Optional `QA_APP_VERSION` overrides the checked-in marketing version. For iOS choose a version accepted by App Store Connect. | — |
| Android | `QA_ANDROID_PACKAGE`, a dedicated QA application ID. Set `PROD_ANDROID_PACKAGE` to the production ID used by your release tooling if it differs from `fun.chronoai.nyxid`. The QA check rejects either production ID. | `QA_ANDROID_KEYSTORE_BASE64`, `QA_ANDROID_KEYSTORE_PASSWORD`, `QA_ANDROID_KEY_ALIAS`, `QA_ANDROID_KEY_PASSWORD`. Keep the signing identity stable for updates. Optional `QA_ANDROID_GOOGLE_SERVICES_BASE64` enables FCM with Firebase configuration matching the QA package. |
| iOS | `QA_IOS_BUNDLE_ID`, `QA_TESTFLIGHT_URL` (the external group's public `https://testflight.apple.com/join/…` link), `APPLE_TEAM_ID`, `ASC_API_KEY_ID`, `ASC_API_KEY_ISSUER_ID` | `IOS_SIGNING_P12_BASE64` (Apple Distribution certificate and private key), `IOS_SIGNING_P12_PASSWORD`, `ASC_API_KEY_P8_BASE64`. The team must be able to provision the app and its Watch app. The team API key needs access for Xcode automatic provisioning and build uploads. |

In **App Store Connect → Apps → NyxID → TestFlight**, configure an external testing group and enable its public link. After each upload, check that Apple has processed the expected version and build. Add it to the linked group and complete export compliance and TestFlight App Review if Apple requires them. Testers who meet the group's enrollment criteria can install once the build is available. If a run stops after upload, check whether Apple already accepted that build number before dispatching another. [Invite external testers](https://developer.apple.com/help/app-store-connect/test-a-beta-version/invite-external-testers/)

For a size investigation, open **Actions → Mobile reference size comparison → Run workflow**. Supply `base_ref` and `head_ref` as branches, tags, full commits or PR head refs such as `refs/pull/123/head`. The comparison builds both revisions and displays AAB, ARM64 APK and unsigned iOS reference IPA sizes with their byte deltas. [Performance handbook](docs/RN_PERFORMANCE_HANDBOOK.zh-CN.md#包大小与稳定性)

For the first dual-platform delivery, record the commit, run link, app IDs, version and build numbers, signing verification results, APK and IPA byte counts, and tester install results for both platforms. Record Apple processing and group availability before confirming a TestFlight install. Repeat with a higher build number and the same package profiles, app IDs and API origin. In the second summary, check the linked baseline run and verify each delta by subtracting its recorded bytes from the new package's bytes.

### Build flow (iOS)

```
pnpm build:ios
└─ APP_ENV=prod node scripts/build-ios.js
   1. expo prebuild --platform ios      # regenerates ios/ from app.config.ts
   2. pod install                        # also runs React Native codegen → ios/build/generated/
   3. xcodebuild archive                 # automatic signing, DEVELOPMENT_TEAM=$APPLE_TEAM_ID
   4. xcodebuild -exportArchive          # produces ios/build/*.ipa
```

#### Expo module registration

The lockfile pins `expo-modules-core` to `55.0.27` and applies
[`patches/expo-modules-core@55.0.27.patch`](patches/expo-modules-core@55.0.27.patch).
The patch backports the Swift definition classifier that avoids repeated
protocol conformance lookups during iOS Expo module registration.
[Upstream Expo implementation](https://github.com/expo/expo/pull/51456)

`expo.autolinking.apple.buildFromSource` in `package.json` matches all Apple
Expo pods so the core and its consumers compile against the same patched Swift
definitions, even when `EXPO_USE_PRECOMPILED_MODULES=1`. This adds compilation
work to a clean iOS build. Keep the patch and source-build override together
until the locked Expo SDK release includes the upstream classifier and its
matching precompiled Apple pods. Then remove both, regenerate the dependency
locks and repeat the native verification with the intended build configuration.

To verify the classifier, use Xcode and an iOS simulator in a disposable
checkout of the revision under test. Install JS dependencies with
`pnpm install --frozen-lockfile` from `mobile/`, then run
`pod install --deployment` from `mobile/ios/`. These steps apply the patch and
resolve native dependencies. The `Mobile iOS dependency compatibility` CI job
checks Pod installation. Use the following steps to compile and execute the test.

1. In `ios/NyxIDMobile.xcworkspace`, add a Swift unit-test target named
   `NyxIDRegistrationTests` with `NyxIDMobile` as its host app. Add
   `node_modules/expo-modules-core/ios/Tests/DefinitionClassificationTests.swift`
   to that target only. Add the test target to the `NyxIDMobile` scheme's Test
   action and use the Debug configuration. In the disposable Podfile, nest the
   test target inside `target 'NyxIDMobile' do`, then run `pod install` again
   so the hosted test can import the app's `ExpoModulesCore` module. The
   shipped app excludes the Pod's test sources.

   ```ruby
   target 'NyxIDRegistrationTests' do
     inherit! :search_paths
   end
   ```
2. From `mobile/`, run the following with an installed simulator UUID, using
   the dev environment from [Environment](#environment). Keep the same
   simulator and derived data path for both commands.

   ```sh
   xcodebuild -workspace ios/NyxIDMobile.xcworkspace -scheme NyxIDMobile \
     -configuration Debug -destination "platform=iOS Simulator,id=$SIMULATOR_UDID" \
     -derivedDataPath .expo/registration-build ENABLE_TESTABILITY=YES \
     DEAD_CODE_STRIPPING=NO build-for-testing
   xcodebuild -workspace ios/NyxIDMobile.xcworkspace -scheme NyxIDMobile \
     -configuration Debug -destination "platform=iOS Simulator,id=$SIMULATOR_UDID" \
     -derivedDataPath .expo/registration-build -only-testing:NyxIDRegistrationTests \
     -resultBundlePath .expo/registration-tests.xcresult test-without-building
   ```
3. Read the result with `xcrun xcresulttool get test-results tests --path
   .expo/registration-tests.xcresult` and confirm that `DefinitionClassification`
   executed and passed. It verifies the kinds of 19 built-in definitions, including static
   and instance functions, views, and events. The app's startup latency has a
   separate measurement protocol.
   [Cold-start protocol](docs/RN_PERFORMANCE_HANDBOOK.zh-CN.md#返回用户的冷启动到首字符)

### Build flow (Android)

```
pnpm build:android
└─ APP_ENV=prod node scripts/build-android.js
   1. expo prebuild --platform android --clean
   2. patch-android-build-gradle.js      # force androidx.core 1.15.0
   3. ./gradlew bundleRelease            # signing properties come from the child environment; passwords never enter argv/logs
                                         # → android/app/build/outputs/bundle/release/app-release.aab
```

### Submit flow (iOS)

```
pnpm submit:ios
└─ APP_ENV=prod node scripts/submit-ios.js
   1. Stage mobile/credentials/asc-api-key.p8 → ~/.appstoreconnect/private_keys/AuthKey_<KEY_ID>.p8
   2. xcrun altool --upload-app --apiKey <KEY_ID> --apiIssuer <ISSUER_ID> --file <latest .ipa>
```

### Submit flow (Android)

```
pnpm submit:android
└─ APP_ENV=prod node scripts/submit-android.js
   Play Developer API v3 (via googleapis):
   1. edits.insert
   2. edits.bundles.upload                # the .aab
   3. edits.tracks.update                  # track="internal"
   4. edits.commit
```

After Play commits the internal release, the submit command prints the accepted version code, uploaded AAB bytes, budget and Play's SHA-256 when supplied. An Actions run also receives this receipt in its summary. To include a tester link, copy the opt-in URL from **Play Console → Testing → Internal testing → Testers** into `DEV_PLAY_INTERNAL_TEST_URL` or `PROD_PLAY_INTERNAL_TEST_URL` for the submitted profile. Without that setting the receipt points the release operator to the Play Console. Testers use an enrolled Google account.

## One-time setup for each contributor

These are the gates between "git cloned" and "shipped a build". Plan on ~30 min total for first run.

1. **Apple Developer account** ($99/yr): https://developer.apple.com → enroll.
2. **Google Play Console account** ($25 one-time): https://play.google.com/console.
3. **App Store Connect API key.** ASC → Users and Access → Integrations → App Store Connect API → `+`. Pick role **App Manager** (or **Developer** at minimum for upload-only). Download the `.p8` **immediately** — Apple only lets you download it once. Save as `mobile/credentials/asc-api-key.p8`. Record Key ID + Issuer ID into `.env.prod`.
4. **Play service account.** Play Console → Setup → API access → "Create new service account" (Google Cloud flow). Grant **Release manager** role on Play Console, with access to the relevant app. Download the JSON key, save as `mobile/credentials/play-service-account.json`.
5. **Android release keystore.** Generate once with:
   ```bash
   keytool -genkeypair -v -storetype PKCS12 \
     -keystore mobile/credentials/release.keystore \
     -alias nyxid -keyalg RSA -keysize 2048 -validity 10000
   ```
   Set `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD` in `.env.prod`.

   > **CRITICAL — back this file + passwords up.** If you lose them, Google Play will never accept updates to your app again. You'd have to publish a brand-new listing with a new package id.

6. **Sign Xcode into your Apple Developer account.** Open Xcode → Settings → Accounts → `+` → sign in with the email matching your `APPLE_ID`. This is what lets `xcodebuild` use `CODE_SIGN_STYLE=Automatic` to auto-manage iOS certs and provisioning profiles.
7. **Fill `mobile/.env.prod`** by copying from `.env.example` and replacing every placeholder.

## Version bumping

`*_IOS_BUILD_NUMBER` and `*_ANDROID_VERSION_CODE` live in `.env.{dev,prod}`. Both Apple and Google reject builds with a version code less than or equal to the last accepted one. **Always bump before a `release:*` command.**

```bash
pnpm bump:ios        # PROD_IOS_BUILD_NUMBER → N+1
pnpm bump:android    # PROD_ANDROID_VERSION_CODE → N+1
pnpm bump:both       # both
```

For an incremental TestFlight build, get the last accepted version and build
number from App Store Connect. Record the pushed Git commit alongside each
accepted build so the next tab can recover its exact source. Compare the
candidate with the previous release commit, including mobile and shared code.
If the previous build included worktree edits, include those edits in a shared
commit and verify the affected screens against the archived build before using
that commit as the starting point.

## Troubleshooting / cleaning

The build scripts only remove old artifacts (`.ipa`, `.xcarchive`) per run and let `pod install` + Gradle handle incremental rebuilds. When that's not enough:

| Symptom | Run |
| --- | --- |
| Builds intermittently failing after dep updates | `pnpm clean:ios && pnpm build:ios` |
| Strange Xcode error with no obvious cause | `pnpm clean:caches && pnpm build:ios` (wipes `~/Library/Developer/Xcode/DerivedData/NyxIDMobile-*`) |
| "I don't know what state I'm in anymore" | `pnpm clean:full && pnpm install && pnpm build:ios` (full reset, ~5 min reinstall) |
| Android: `Could not find tools.jar` | `export JAVA_HOME=$(/usr/libexec/java_home -v17)` |
| iOS: signing prompt mid-build | Confirm Xcode → Settings → Accounts has your Apple ID and the team matches `APPLE_TEAM_ID` |
| TestFlight rejects with "build number not greater" | `pnpm bump:ios` then rebuild |
| Play rejects with "versionCode used" | `pnpm bump:android` then rebuild |
| `altool` complains about missing `.p8` | Confirm `mobile/credentials/asc-api-key.p8` exists, then re-run `pnpm submit:ios` |

## What ships in git vs. what stays local

| In git | Gitignored |
| --- | --- |
| `app.config.ts` (Expo config, env-driven) | `.env`, `.env.dev`, `.env.prod`, `.env.local` |
| `scripts/lib/load-env.js` | `credentials/asc-api-key.p8` |
| `scripts/build-{ios,android}.js` | `credentials/release.keystore` |
| `scripts/submit-{ios,android}.js` | `credentials/play-service-account.json` |
| `scripts/bump-version.js`, `scripts/clean.js` | `android/` (regenerated each build) |
| `scripts/patch-android-build-gradle.js` | `ios/build/`, `ios/Pods/`, `ios/.xcode.env.local` |
| `google-services.json` (Firebase) | |
| `.env.example` | |

## Legal documents (Privacy + Terms)

Privacy Policy and Terms of Service share the markdown sources in `frontend/public/legal/privacy.md` and `frontend/public/legal/terms.md`. The frontend build renders static `/privacy` and `/terms` HTML from those files; the mobile app reads the markdown directly.

Mobile fetches them at runtime from `${LEGAL_BASE_URL}/legal/{privacy,terms}.md` and renders with `react-native-markdown-display`, styled to match the mobile theme. The web build uses `react-markdown` + `remark-gfm` to compile the pages; nginx caches the HTML for 24 hours and revalidates unchanged pages by content hash afterward.

To update the text:

1. Edit `frontend/public/legal/privacy.md` or `frontend/public/legal/terms.md`.
2. Update the `effective_date` in the YAML frontmatter.
3. Redeploy the frontend.

No mobile rebuild is required. The web pages can remain in a browser cache for up to 24 hours after a frontend deploy; mobile fetches the source on the next screen open.

OSS forks: set `*_LEGAL_BASE_URL` in your `.env.*` to your own deploy origin (or a different host hosting the same `/legal/*.md` files).

## Architecture

```
mobile/
├─ app.config.ts                  # Expo config — resolves env via shared loader
├─ index.ts                       # RN entry point
├─ assets/                        # Icons, splash, notification icon
├─ google-services.json           # Firebase config (Android)
│
├─ scripts/                       # Build / submit / clean orchestrators (all in JS)
│  ├─ lib/load-env.js             # env loader + DEV↔PROD per-field fallback
│  ├─ build-ios.js                # prebuild → pod install → xcodebuild archive + export
│  ├─ build-android.js            # prebuild --clean → patch gradle → gradlew bundleRelease
│  ├─ submit-ios.js               # xcrun altool → ASC TestFlight
│  ├─ submit-android.js           # googleapis → Play Internal testing
│  ├─ bump-version.js             # increments build numbers in .env.*
│  ├─ clean.js                    # explicit cache wipes for edge cases
│  └─ patch-android-build-gradle.js  # forces androidx.core 1.15.0
│
├─ src/
│  ├─ app/                        # Navigator, root, deep-link routing
│  ├─ features/
│  │  ├─ auth/                    # Login, auth session context, MFA verify
│  │  ├─ assistant/               # Persisted chats, native SSE, scoped confirmations
│  │  ├─ services/                # Catalog and service connections
│  │  ├─ agents/                  # Specialist profiles, grants, memory, lifecycle
│  │  ├─ activity/                # Challenge list + detail
│  │  ├─ approvals/               # Granted permissions, revoke flow
│  │  ├─ account/                 # Profile, sessions, TOTP, settings, account deletion
│  │  └─ legal/                   # Privacy, terms
│  ├─ components/                 # Reusable UI primitives and workspace drawer
│  ├─ hooks/                      # useNetworkStatus and shared native hooks
│  ├─ lib/
│  │  ├─ api/                     # HTTP client (mobileApi.ts, http.ts), error mapping
│  │  ├─ auth/                    # SecureStore session persistence, JWT parsing
│  │  ├─ notifications/           # APNs + FCM registration, deep-link payloads
│  │  ├─ telemetry.ts             # PostHog init (opt-in)
│  │  └─ env.ts                   # `IS_DEV_BUILD`, `ALLOWED_EMAILS` from process.env
│  └─ theme/                      # Design tokens, mobile-specific theme
│
├─ ios/                           # Generated by expo prebuild; committed (manual customizations OK)
└─ android/                       # Generated by expo prebuild on every Android build (gitignored)
```

## Backend endpoints this app talks to

All under `/api/v1` on the configured `*_API_BASE_URL`. The workspace API families and supported operations are listed in [RN Web parity scope](docs/RN_WEB_PARITY.md); the retained mobile auth and approval paths include:

| Endpoint | Used by |
| --- | --- |
| `POST /auth/login` | Email + password login |
| `POST /auth/mfa/verify` | MFA second-factor verification |
| `POST /auth/mfa/step-up` | Upgrade the current live session before approving another sign-in |
| `POST /auth/device/preview` | Preview a login request's requester context |
| `POST /auth/device/approve` | Approve a device login with the human session |
| `POST /auth/device/deny` | Reject a device login with the human session |
| `GET /approvals/requests?status=pending` | Pending challenges list |
| `GET /approvals/requests/{id}` | Challenge detail |
| `POST /approvals/requests/{id}/decide` | Approve / deny a challenge |
| `GET /approvals/grants` | Granted permissions list |
| `DELETE /approvals/grants/{id}` | Revoke a grant |
| `POST /notifications/devices` | Register APNs / FCM push token |
| `DELETE /users/me` | Account deletion (Apple HIG requirement) |

## Deep links & push

- Custom URL scheme: `{APP_SCHEME}://challenge/{challenge_id}` → opens the challenge detail screen
- Device login scheme: `nyxid://login/device?user_code=...` -> loads the public request review; approval requires a separate authenticated action
- The QR scanner accepts HTTPS or `nyxid://` login URLs but extracts only `user_code`; API calls always use `*_API_BASE_URL`
- Supported push payload fields: `deeplink`, `url`, `challenge_id`, `challengeId`
- Universal Links: when `*_UNIVERSAL_LINK_HOST` is set, that host is added to iOS `associatedDomains` and Android's intent filter. The configured host list and shared `shared/native-app-links.json` paths include device login. Android HTTPS filters remain profile-local opt-in through `*_ANDROID_HTTPS_APP_LINKS=true` after every selected host serves Asset Links. See [App links](docs/APP_LINKS.md) for the built-in login-link flow and server setup.
- React Navigation accepts the configured app scheme and every embedded API/frontend origin plus the link host; the universal-link settings are the same for both domain sets (see [Domain migration](docs/DOMAIN_MIGRATION.md)).

The `expo-notifications@55.0.17` Swift backport serializes delegate-registry
mutation, invokes delegates outside the lock, preserves each unhandled response
for replay, and completes each notification response once. After a frozen install,
run its regression suite from `mobile/` on macOS with Swift Command Line Tools:

```sh
node --test scripts/notification-manager.test.js
```

The runner compiles the installed `NotificationCenterManager.swift` unchanged
under Thread Sanitizer, substituting only the Expo/UIKit result type and
UserNotifications framework types. It checks selective pending-response replay,
reentrant and concurrent registration/removal, and response completion, including
200 concurrent dispatch cycles. The macOS iOS dependency CI job runs this suite;
the ordinary test command skips it on non-macOS hosts. It needs no Xcode app,
simulator, signing or notification service. Real APNs delivery and iOS application
lifecycle integration remain separate device checks.

## Session

- Access + refresh tokens persist in `SecureStore` (iOS Keychain / Android EncryptedSharedPreferences).
- Cold start reads the saved session before choosing `Assistant` or `Auth`. If secure storage is temporarily unavailable, the app retries in the foreground. After six seconds the user can keep waiting or open sign-in manually.
- 401 after refresh failure triggers a full sign-out (state + storage + push deregistration).

## Key source files

- `app.config.ts` — Expo config; per-field DEV↔PROD fallback resolved via `scripts/lib/load-env.js`
- `src/lib/api/baseUrl.ts` — single runtime API base resolver and endpoint URL builder; reads `EXPO_PUBLIC_API_BASE_URL` once
- `src/lib/api/http.ts` + `src/lib/api/mobileApi.ts` — HTTP client and API operations; use the shared URL builder
- `src/features/auth/AuthSessionContext.tsx` — auth state, token refresh, telemetry init
- `src/lib/auth/sessionStore.ts` — SecureStore wrapper
- `src/app/linking.ts` — deep link → screen routing
- `src/lib/notifications/pushNotifications.ts` — APNs / FCM registration + payload handling

### MFA rollout notes

No new environment variables are required. Enable `auth:mobile-mfa` globally,
for org cohorts or per person after compatible app builds are distributed and
all API replicas are upgraded. Existing legacy/exempt sessions keep their normal
expiry; step-up never extends it. Sid-less legacy refreshes acquire a fixed
30-day session on first refresh. Old-replica in-flight device/login codes and
login approvals lacking assurance fail closed; restart those requests. New
server challenges remain authoritative for sign-in UI even before capabilities
are available. Account/request changes discard pending step-up retries.

Skipped mobile MFA records metadata-only `mfa: skipped_mobile_rollout` in a
`social_login` audit for redirect sign-in or a `social_token_exchange` audit for
native exchange. Both paths emit `auth.mobile_mfa_exempted` through the existing
telemetry consent gates.

#1970 is unreleased and is not included in v0.73.0. Production replicas at
v0.73.0 or earlier never enforced session assurance. During a mixed upgrade,
sessions those replicas issue (including MFA-less web social sign-ins) lack
assurance and upgraded replicas treat them as existing devices. Rolling back
to v0.73.0 removes social MFA enforcement. Only environments that ran unreleased
#1970 builds have rejecting replicas to drain. Deploy the web step-up UI only
after all API replicas support the route.

### iPad layout

The iOS target is universal (iPhone and iPad). iPhone starts in portrait; iPad
supports all orientations and resizable multitasking windows. The Expo config,
committed Xcode target and Info.plist are checked together by
`pnpm check:native-sync`. These native configuration changes require a new
installed binary; an existing iPhone-only TestFlight build cannot gain iPad
support from a JavaScript reload.

Windows at least 900pt wide show a persistent 300pt sidebar beside the retained
chat/content navigator. Narrower windows use the push drawer, capped at 360pt.
Chat transcripts and composers keep their existing device-local reading-width
preference and fit the available content column. Settings sheets become centered
720×860pt maximum cards at 768pt and above; keyboard/window changes constrain the
same mounted surface. Smaller split windows retain the phone layout. Settings
rows wrap according to measured width and text scaling.

The machine desktop viewer follows the current iPad window without requiring a
full-screen orientation lock; iPhone retains its existing landscape entry and
portrait restoration. Release acceptance must cover a fresh universal iPad build,
portrait/landscape, narrow split and floating windows, keyboard changes and
physical-device touch, in addition to focused automated layout regressions.

### Native drawer and chat display

Signed-in management uses one retained pull-up drawer over the current chat.
Nested routes have Back and Close; dirty drafts and critical writes guard Close,
backdrop, drag, accessibility Escape and Android Back. The handle is separate
from page scrolling. Reduced motion avoids sliding/spring travel. The full
[route inventory](docs/NATIVE_WORKSPACE_ROUTES.md) includes Services, agent
creation/details/skills, shared legal/device/auth entries and cold-link fallbacks.

Settings → Display applies device-local chat layout across personal, specialist,
contextual and group chats. Composer maximum defaults to 120pt and adapts above
the keyboard; it does not add blank space. Wide windows expose chat column width
(default maximum 758pt). Phones omit that ineffective control. Reset affects chat
layout only. Measured transcript, composer and horizontal-strip fades indicate
remaining content without intercepting taps or replacing scroll-follow logic.

Native validation includes mobile tests, TypeScript, native dependency sync and
iOS/Android JavaScript exports. Simulator/emulator execution covers development
runtimes; physical-device and release-build verification remains separate.
RN-web, native transcript rail and machines remain outside the supported native
capabilities.

The chat toolbar offers Camera, Photos and Files under "+" through the native
pickers. Images convert to JPEG when needed; shared upload limits and lifecycle
checks apply. Eligible private/specialist/NyxBot chats use server dictation,
matching web: discover dictation options, automatically choose the available
default, stream PCM24k to the private conversation's dictation WebSocket, then
review and explicitly Insert text or Discard. Capture is ephemeral and never
sends a message. Microphone denial offers Settings. Tap starts/stops; holding
the microphone records until release. Native has no OS recognizer fallback or
source selector. Crew dictation is unsupported, matching web; the keyboard's
own microphone remains available.

A separate waveform action opens conversational voice for eligible private chats
when the server enables `assistant:voice`. It automatically selects the available
server default and uses the existing voice session/stream/control contract.
Real GPT transcription and spoken responses require an authenticated real NyxID
backend with provider access, flags and credits. Synthetic fixture transcripts
and contract tests establish lifecycle behavior only.

## Crash diagnostics and release artifacts

Policy-2 consent gates automatic iOS native/JS diagnostics and Android JS errors
and JS fatal errors. Android JVM/NDK native crashes are not captured. All data
uses the authenticated NyxID relay. The local Expo module pins PLCrashReporter
1.12.0 and is called only from JS, without app/scene delegate hooks. See
[CRASH_REPORTING.md](../docs/CRASH_REPORTING.md) for the protected native buffer,
raw-file purge points, fatal-handler ordering and tests.

Release scripts generate an artifact UUID, preserve the Hermes composed map and
bundle, and preserve iOS dSYMs with UUIDs immediately after archive. Private
artifacts live in `release/crash-artifacts/<platform>/<version>-<build>-<artifact>`.
Install the build uploader with `npm ci --prefix tools/crash-artifacts` from the
repo root. Upload runs only with CRASH_ARTIFACTS_SENTRY_AUTH_TOKEN, _ORG and
_PROJECT_MOBILE together. Keep those build secrets outside Expo public config.
The report's app version/build always comes from the installed native binary.

Before distributing each TestFlight or Play build, an administrator must register
its installed platform, marketing version and build number/versionCode in
NyxID Admin → Crash reports → Unverified releases, or call
`POST /api/v1/admin/crash-reports/releases` with
`{"platform":"ios","app_version":"1.0.4","app_build":"45"}` (use `android`
for Play; optional `artifact_id` is supported). Store binaries have no
server-reachable manifest, so mobile registration cannot be automatic. Unknown
builds are retained and shown separately; only registered releases count in the
version summary. Registration later verifies existing rows without backfill.
