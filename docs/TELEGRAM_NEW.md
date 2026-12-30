# Telegram bot creation

`telegram-new` adds Telegram's native bot creation to **Channel Bots → Add Channel Bot**. Customers can start in NyxID or in the Telegram manager chat. A website request saves the destination before creation and connects automatically. A Telegram-first creation receives a private claim code so the customer can choose the destination in NyxID. NyxID retrieves and encrypts the child bot token on the server. The display labels are **Telegram** for `telegram-new` (create a bot) and **Telegram bot token** for `telegram` (connect an existing bot). The platform identifiers, API routes, CLI arguments, and existing saved connections are unchanged.

This is a channel configuration capability. The wider onboarding wizard, onboarding drafts, Mini Apps, and Meta login flows are outside this change.

## What the customer sees

Starting from the website takes two application steps:

1. **Continue in Telegram.** Choose **Telegram** in the **Add Channel Bot** modal and use its **Scope** and **Label** fields. `/channel-bots?connect=telegram-new` opens the same modal over the Channel Bots list. One click saves the authenticated creation request with `auto_connect: true` and opens the manager chat. This action authorizes NyxID to connect one fresh bot created through that private handoff.
2. **Create your bot.** The manager chat names the destination and website and explains that creating the bot connects it automatically. Tap **Start** if Telegram asks, then **Create bot** and finish Telegram’s native name/username form. Suggestions come from the saved label and remain editable. The verified creation webhook records the bot; a server worker retrieves and encrypts the token and installs the message webhook. No separate **Approve this bot** or **Connect bot** action is required for new website requests.

The modal updates automatically, closes on connection, and opens the connected bot’s settings. The manager also sends a best-effort completion message with **Open your bot** as the primary action, linking directly to the new Telegram chat. **Bot settings** is a secondary link. The user can stay in Telegram throughout creation and connection; no return to NyxID is required to finish connecting. Telegram requires the user to tap the chat link; the manager cannot force a chat switch. Connection continues if the user closes the modal or the browser. Only **Cancel setup** cancels the request. Choosing an AI agent for replies remains part of the existing bot settings; connecting the channel alone does not configure an agent.

Registration opened from an organization specialist’s Agent details keeps the specialist’s organization fixed. A saved Telegram request resumes only when its owner matches that organization. A request for a personal account or another organization is not adopted, relaunched, cancelled or connected from this contextual flow. The customer can open the existing setup separately or choose another platform. A matching request retains its saved label and organization. Completion returns to the same agent’s Available bots; selecting the bot and verifying the messaging account remain separate steps.

Contextual owner checks use the saved request even while its configuration is invalidated or unavailable. They hide a foreign request’s setup notice and recovery controls. Matching-owner cancellation and legacy completion remain available independently of creation-form recovery readiness; opening a creation form also requires the current recovery configuration and generation fences described below.

These are two application steps, not a guarantee of two physical taps. Telegram controls its Start prompt and creation form. The direct `t.me/newbot/...` form link cannot carry an arbitrary setup identifier, and `ManagedBotCreated` does not echo the keyboard’s `request_id`. The private `/start` handoff is retained to correlate the Telegram sender with the saved NyxID request. It does not establish a verified Telegram login identity for the NyxID account.

The manager sends ordinary setup instructions and the saved destination before a separate **Create bot** keyboard. The website reports sending, rejected, unknown, or accepted delivery when an attempt was recorded; absent delivery metadata is shown as unavailable rather than an unconfirmed send. The website localizes these delivery explanations and safe reason guidance in English, Simplified Chinese and Traditional Chinese. **Accepted** means Telegram returned a valid message ID; it does not prove the client displayed a button, a bot was created, or an agent replied. A rejected or unknown message leaves the page waiting for verified creation, with an explicit recovery action where eligible. There is no client-upgrade claim inferred from an API error.

An instruction-send rejection remains retryable. After accepted instructions, keyboard failure or an uncertain response is acknowledged and recorded so Telegram does not repeatedly dispatch it. Duplicate webhook updates cannot replay a started keyboard; a new explicit `/start` can retry the same live request after the current attempt finishes or its current phase’s 45-second dispatch horizon passes. `attempted_at` records the current phase start: instructions and keyboard each renew it transactionally only while the exact claim is still live. Before sending, NyxID requires the full 20-second provider-call budget to fit inside that phase’s horizon; a slow write or commit cannot dispatch on an aged claim. This preserves the original sender, creation boundary, destination, revision and expiry. Database-only admission, phase and outcome transactions retry definite transient conflicts without replaying Telegram sends. A lost outcome write leaves delivery unconfirmed; no automatic send worker replays it. An explicit start for an expired setup receives an expiry reply. If the live setup context has closed, the reply directs the user to review the setup without authorizing a new destination.

**Open creation form** opens Telegram's documented native `https://t.me/newbot/{manager}/{suggested_username}?name=...` form for the saved request after its private sender handoff. Use the same Telegram account and check the saved NyxID destination. The instruction message offers an explicit **Open creation form** button and two alternative usernames when eligible. This action creates no NyxID bot, assistant, request or route. It cannot authorize an expired, cancelled, terminal, unbound, legacy consent, Telegram-first claim, or platform-installation setup request. New website requests explicitly record standalone origin or the exact hosted link/watch provenance. Legacy rows without that origin keep their existing handoff but cannot use the new recovery. Hosted recovery refuses a deleted, replaced, expired or retargeted link, watch, specialist or source; it never chooses a replacement. Hidden group-member sources retain their original visible group return path.

For an eligible, unexpired website-first `waiting_bot` setup, the manager's scoped instructions and both hosted and standalone web setup lead with submitted-form guidance: check the saved setup's progress in NyxID before any repeat; while creation is unconfirmed, wait and check again without submitting another form. When **Create bot** or the native form fails to open, use the same Telegram account in an up-to-date official Telegram client supporting managed bot creation, open the existing manager private chat, reveal its bot keyboard and tap **Create bot**. The official mobile app is an example, without a validated client/version claim. If the keyboard is still absent, send `/start` once in that same chat for the same live setup and displayed destination. The web recovery area provides **Check progress**, including on the hosted full-page caller. Recovery keeps the setup and destination; it does not ask the person to restart NyxBot, create another assistant or start another request. Legacy, Telegram-first and platform-installation flows retain their existing guidance and authority boundaries.

The provider form URL is not a revocable NyxID capability and carries neither the setup challenge nor a request ID. A copied URL may still open Telegram after NyxID expiry. The UI removes known-expired recovery actions and cached links. An in-flight form response is discarded after an account, caller request or hosted-link change, an unsuccessful current-progress refresh, or a setup notice/refusal in either the refreshed request or returned DTO; both observations must still match the saved request, revision, destination owner, waiting status and live expiry. A failed progress read discards any cached form link; a later successful read does not restore it without fresh form issuance. The existing setup notice and its recovery links take precedence over creation guidance; the standalone modal retains its read-only **Check progress** action with a notice. Server admission still requires fresh original private `managed_bot_created` proof, the already-bound sender, update/time/manager observation and live authority. `managed_bot`, username lookup, `/recover`, API acceptance and browser navigation do not substitute for creation proof. A person submitting multiple provider forms can create remote extra bots; NyxID consumes at most one bot per request. Direct-link event semantics and actual replies require the live verification gates below.

Starting from the Telegram manager chat also has two application steps:

1. **Create your bot.** Send `/start` without a payload, tap **Create bot**, and finish Telegram’s native form. When no active website request is bound to that creator, the manager sends the bot username, a private claim code, and a **Connect in NyxID** button. The code is valid for up to 15 minutes, within the original creation’s 60-minute recovery window. It is sent immediately, even if Telegram’s initial management confirmation is still arriving.
2. **Connect in NyxID.** Open the link and sign in if needed. The page previews the bot, fills its label, and lets you choose Personal or an organization you manage. Click **Connect** once. NyxID saves the destination and connection job, then completes setup on the server. If Telegram is still confirming creation, the page offers **Retry** without consuming the code. Nothing connects on page load.

The private Telegram message also includes a URL without a code and the code itself. If Telegram’s in-app browser does not share your NyxID session, open that URL in your usual browser and enter the code. Share the code only with NyxID: anyone holding it can claim the bot into an account they control, just as someone holding a BotFather token can register that bot. The child token itself is never sent to the customer.

The normal customer path does not use BotFather or require copying a token. The platform administrator still needs BotFather for the manager setup below. Requests saved with the previous flow retain its Telegram consent and browser completion; cancel and restart to use automatic connection.

## Administrator setup

Use a dedicated manager per environment. Do not reuse the NyxID notification/approval bot. Configure the manager before connecting it as a channel; an existing ordinary channel bot cannot be promoted to manager in place.

1. In BotFather, create or select the platform's manager bot and enable management of other bots. Its Bot API `getMe` response must contain `can_manage_bots: true`.
2. Confirm that `BASE_URL` is the externally reachable HTTPS backend origin and `FRONTEND_URL` is the browser application origin. Telegram must be able to POST to the backend. The customer return link must reach the frontend.
3. Open **Admin → Platform Credentials → Telegram — bot creation**. Enter the manager bot token and save.
4. Saving validates the manager identity and existing webhook, encrypts its token, sets its webhook, and checks Telegram's reported webhook configuration. A failed save stays unavailable until a successful retry. The webhook callback is:

   ```text
   {BASE_URL}/api/v1/webhooks/channel/telegram-new/manager
   ```

5. Run the staging checks below before enabling this configuration for customers.

The manager webhook subscribes to `message`, `edited_message`, `channel_post`, `callback_query`, and `managed_bot`, with one concurrent delivery connection. Configuration does not discard pending Telegram updates. A manager pointing at a different webhook is rejected.

Rotating the manager token for the same bot preserves the webhook verification secret. This version rejects explicit webhook-secret regeneration. To change manager identity, delete the saved managed channel connections and finish or cancel active creation requests, then clear the configuration and save the new manager. Clearing permanently deletes NyxID's saved manager token, identity, webhook secret, and observation period. It also attempts to remove the manager's own webhook, preserving any webhook belonging to another application. A Telegram API failure is logged and does not prevent local deletion, including when the manager was already deleted in BotFather or its token was revoked. It does not delete child bots from Telegram.

Deleting and recreating a manager in BotFather gives it a new numeric bot ID and token, even when its username is reused. Updating its display name or icon does not update NyxID's saved credentials. To replace it:

1. Cancel unfinished Telegram creation requests and delete saved managed channel connections tied to the old manager. Deleting a channel connection also disables its conversation routes.
2. Open **Admin → Platform Credentials → Telegram — bot creation** and choose **Clear provider**.
3. Enable bot management for the replacement in BotFather, then save its new manager token in NyxID.
4. Start a fresh creation request and use its new **Open Telegram** link. Previous setup requests and links do not transfer to the replacement manager.

This clears NyxID's saved configuration. If the public Telegram profile shows the replacement but a Telegram client still opens "Deleted Account", check the username in another Telegram client; clearing NyxID cannot reset Telegram's own username resolution or chat history.

## Using the manager as a channel bot

After configuring the manager, connect the same bot through **Channel Bots → Add Channel Bot → Telegram bot token**, supplying its current token and choosing the channel's personal or organization owner. The ordinary CLI token-registration path works too. Possession of the valid bot token and write access to the selected NyxID owner are required; the remote bot can have only one active channel connection. A channel bot that has not yet been configured as the manager must first be disconnected, configured in Platform Credentials, and connected again.

Verification of a deleted channel is rejected, and repeating its deletion cannot change the manager webhook. If another operation on the same Telegram bot is still running, NyxID returns a conflict; retry after that operation finishes. Before changing an ordinary channel's webhook, NyxID verifies that its token belongs to the recorded Telegram bot. A mismatched stored token cannot change another bot's webhook.

NyxID keeps the manager webhook and its verification secret. Ordinary private, group, and channel messages flow through the channel's conversation routes. For public help, assign a dedicated Agent Key with a callback URL as the **default agent**; unmatched senders then reach that agent. An exact conversation route can choose a different agent for a particular chat. For personal-only conversations, use your private Telegram chat ID (your numeric Telegram user ID) and leave the default agent off. Telegram's group privacy mode still controls which group messages Telegram delivers; use appropriate bot/admin permissions or disable privacy mode in BotFather if the bot should receive ordinary group messages.

**Every manager-channel callback carries only delivery authentication and a message-bound reply token.** NyxID never adds `X-NyxID-User-Token` for this credential source, including explicit conversation and sender routes. The receiving agent can reply through `POST /api/v1/channel-relay/reply`, but an inbound Telegram message does not delegate the channel owner's NyxID service permissions. Other channel bots retain their existing scoped owner-token behavior. Scope any credentials held directly by the public agent separately. Telegram senders are not automatically mapped to NyxID accounts; account-specific operations require a separate authenticated workflow.

A plain `/start` welcomes chat users and offers **Create bot** when the manager channel is active. Payload-bearing setup links and `/recover` keep their existing workflow, including commands addressed to the configured manager username. Creation events, manager commands, and callback queries remain reserved and are never forwarded to the agent. Generic agent inline-button callbacks are not supported. Ordinary replies retain the referenced message ID. Direct NyxID delivery can extract forwarded/quoted text, captions, hidden link destinations and available author information; NyxBot gateway delivery has the limitation described below. The manager's own setup messages remain excluded. Forwarded and quoted material is labelled as third-party reference data. Recognizable claim codes are removed from ordinary text, captions, and supported link metadata before relay; claim messages use Telegram's protected-content option. This reduces accidental disclosure, but is not a general secret detector: users must still enter claim codes only in NyxID. Neither raw updates nor message bodies are persisted by NyxID.

After authentication and classification, each backend process reserves one of **32 concurrent deliveries** for an ordinary relay update. A shutdown-tracked task holds the slot through admission and the callback. NyxID returns HTTP 503 for saturation, an unresolved competing claim, an expired or replaced claim without a confirmed commit, an admission timeout, a transient database or transaction failure, or a 429 or 503 from an admission dependency. This includes temporary authority and readiness failures. Telegram can redeliver these updates. Authentication failures, including manager credentials that cannot be decrypted, still return an error status before admission, so Telegram retries them too.

NyxID returns 200 for a confirmed duplicate and drops permanent refusals with 200 and no callback. These include malformed ordinary messages, missing or invalid update IDs, invalid owner IDs, authorization refusals, unavailable owners and deterministic storage validation failures. When an update ID is available, NyxID commits a receipt for the refusal so redelivery cannot revive the message. Diagnostics contain metadata only. The same policy applies to the default and scoped manager URLs. Commands, guide handling, bot creation and management keep their own acknowledgement rules.

The ordinary relay uses the numeric manager bot ID and Telegram `update_id` as its deduplication key. Edits have distinct updates even when the message ID is unchanged. A 30-second claim is fenced by its unique claim ID. For a routed message, the metadata insert and a 30-day committed marker share a majority transaction. The marker contains hashed identity and coordination metadata only. A terminal skip such as a missing route records a receipt without dispatch. Unsupported updates with no ordinary message do not enter the relay.

The handler waits up to ten seconds from webhook entry for ordinary admission. The [Bot API webhook](https://core.telegram.org/bots/api#setwebhook) retries unsuccessful deliveries for a finite period. The public Bot API implementation uses a 60-second connection idle timeout. A timeout or HTTP disconnect leaves the task running. If admission commits, the task dispatches once with the configured callback timeout plus ten seconds. A repeated transaction can resume only its own confirmed insert before dispatch. A process crash between commit and dispatch can still lose the callback. Redelivery never retries a committed update, including one with an unknown send outcome. Deliveries can complete out of order. Shared pending updates, KMS latency and delivery errors can still delay bot creation.

The channel reports `credential_source: "telegram_manager"`. Replies and media operations resolve the current manager token from Platform Credentials, so token rotation there takes effect without editing the channel. Rotation does not revoke this channel binding. The channel does not retain a second token or expose the shared webhook secret. **Verify Bot** checks the live Telegram webhook URL and all five required update subscriptions without changing them; a mismatch reports an error directing the operator to Platform Credentials. Existing managers saved before this support need an administrator to save Platform Credentials again to subscribe to edited messages and channel posts. Saving credentials temporarily marks the manager unready; a failed save keeps both roles unavailable, and channel responses show that configuration problem. Save successfully and use Verify Bot if the channel needs reactivation.

Repeating **Add Bot → Telegram bot token** for a manager already connected under the selected owner reuses its existing channel and runs live verification. The API returns HTTP 200 for recovery and HTTP 201 for a new channel. Recovery preserves the channel ID, saved label, owner, and conversation routes, and works even when that owner has reached the bot limit. It still requires a valid submitted token and a ready manager configuration; it never replaces the shared webhook or saves a second token. Registration saves a new channel before checking its webhook, so a failed check can leave a saved connection with a failed status. The list refreshes after failed registration attempts so that connection is visible. Re-save **Admin → Platform Credentials → Telegram — bot creation** if the manager webhook needs repair, then retry **Add Bot** under the same owner or use **Verify Bot** on the existing channel.

If **Add Bot** still reports that the manager is already registered, check both Personal and organization scopes for its existing entry. Only one active channel connection is allowed for the manager identity; a connection owned by another account must be managed by that owner. Ordinary token-backed channels are not converted into manager channels by retrying registration. Once the manager channel is active, assign a default agent or an exact chat route so ordinary messages can receive replies.

Deleting the channel disables its routes and leaves bot creation available. Clearing or replacing the manager requires deleting this channel connection first, in addition to completing the existing managed-child/request cleanup. Upgrade **all backend replicas before registering the manager channel**: older replicas drop ordinary manager messages and do not understand its shared credential source.

The implementation acceptance plan and verification record are in [TELEGRAM_MANAGER_CHANNEL_PLAN.md](TELEGRAM_MANAGER_CHANNEL_PLAN.md).

## Returning and recovering

An unfinished request is saved on the server for 15 minutes, bound to the signed-in NyxID actor and its original destination. **Channel Bots** displays **Resume Telegram setup** while a request is active; this reopens the modal. The bot detail page’s **Continue Telegram setup** link and the manager’s return link also open this modal. If the browser session was lost, sign in to the same account first.

While the modal is open, its selected flow, draft label, draft destination, and nonsecret request ID are retained in `/channel-bots?connect=telegram-new&label=...&target_org_id=...&request_id=...` using replacement navigation. Label and Scope lock as soon as saving starts; once a request exists, its server-saved label and destination take precedence and the fields stay locked until cancellation. Reloading or reopening that URL restores the modal and can find an already completed request. Dismissing the modal removes `connect` while retaining the draft and request ID; refresh then keeps the list visible, and **Resume Telegram setup** reopens the flow. A response arriving after dismissal does not reopen the modal. Switching platforms clears credential fields without cancelling the saved Telegram request. Reading a saved request still requires the initiating actor and current destination access. Launch challenges and bot tokens are never stored in browser storage or the NyxID page URL.

A claim arrives in the link’s `claim` query parameter, which is removed with `history.replaceState` before router construction, authentication requests, or telemetry boot. The nonsecret `claim_entry=true` flag identifies the standalone claim page, which remains separate from the creation modal. A signed-in visitor’s code stays in page memory. For sign-in redirects only, the code and a bounded expiry temporarily use `sessionStorage`; the authenticated claim page reads them once and removes them. The form waits for the actual user identity before consuming this handoff. Codes never enter `localStorage`, cookies, `return_to`, query keys, or mutation variables. Redemption, expiry, leaving the claim page, and an account switch discard the code; reloading after the page consumed it requires the original link or manual entry.

The open Telegram flow polls active requests every two seconds while visible, refreshes on focus, and offers **Check progress**. Closing the modal or choosing another platform stops its polling; the list's resume banner refreshes on focus and after setup actions. **Reopen Telegram** issues a fresh launch link for the same saved request. A blocked popup has an **Open Telegram** fallback link. Neither returning nor polling creates a new request.

After a fresh creation event, a database-backed worker completes the connection independently of the browser. Every backend replica scans due requests; atomic scheduling claims and the existing per-bot renewable lease coordinate attempts. Connection work is deferred from the webhook response so Telegram can acknowledge the creation delivery before the worker checks for pending updates. Temporary failures retry with backoff. Standalone setup retains its 15-minute expiry until a pending channel bot is saved. A new hosted request records the pinned link deadline (nominal expiry plus the existing 30-minute grace), capped by its captured specialist watch deadline when present. Prompt admission, recovery and fresh creation consumption use that stored deadline together with the live context checks; existing requests keep their stored expiry. Provisioning then survives expiry and reuses the saved bot ID, encrypted token, and webhook secret. It cannot reactivate a deleted/suspended bot. Cancellation before provisioning releases the request, but does not delete a bot already created inside Telegram.

New automatic requests accept only a fresh `managed_bot_created` event from the private sender bound by their start challenge. They reject recovery commands and creation updates preceding that handoff. An expired or cancelled request must be restarted to create a new bot; an existing bot can be connected through **Telegram bot token**. With no bound website request, `/recover @YourBotUsername` issues a fresh claim for the creator’s unconsumed creation and invalidates the previous code. Duplicate creation deliveries do not rotate a successfully delivered code. An unstarted redeemed request must be cancelled before a fresh claim can be issued. Once a pending channel bot has been saved, the creation is permanently retired: deleting that bot does not reopen it. Retry the saved connection or use the manual token path. `/recover` reports when there is already a saved connection.

Legacy manual requests retain `/recover @YourBotUsername` for recorded unconnected creations up to 60 minutes old, followed by fresh named-bot consent and browser confirmation.

A subsequent Telegram management event conservatively suspends a connected bot. The event's user field identifies its creator and is not treated as proof of current ownership. Messages and replies stop; the bot continues reserving its remote identity until deleted. Neither Verify nor Retry can reactivate it. Suspension takes effect when NyxID observes the management event; a child token can remain valid after a transfer until Telegram resets it. To retain the bot, delete its NyxID connection and use the Telegram bot token option with its current token. Deletion also disables its NyxID conversation routes; recreate agent assignments afterward. Alternatively, create a different bot through the Telegram option. A bot with recorded management changes is ineligible for `/recover`. Once any NyxID connection has started provisioning for the bot, it cannot be claimed by a new creation request, including after deletion; retry uses the original saved connection.

## API and storage

All request routes require a person session or ordinary person access token; API keys, service accounts, relay tokens, and delegated auth are rejected. Destination write access is checked when beginning and connecting. An actor can cancel their own unstarted request even after losing organization access.

| Method | Route, relative to `/api/v1` | Result |
| --- | --- | --- |
| GET | `/channel-bots/telegram-new` | Availability and the actor’s current request; optional `?request_id={uuid}` reads a specific request, including a completed one |
| POST | `/channel-bots/telegram-new` | Save `{label, target_org_id?, auto_connect?}` and return a Telegram launch URL; the website sends `auto_connect: true` |
| GET | `/channel-bots/telegram-new/requests/{id}` | Read an actor-owned request with destination access |
| POST | `/channel-bots/telegram-new/requests/{id}/launch` | Replace the start challenge and return a fresh link |
| POST | `/channel-bots/telegram-new/requests/{id}/creation-link` | Issue the eligible saved request's primary creation URL and two username alternatives; empty body |
| POST | `/channel-bots/telegram-new/requests/{id}/regenerate-username` | Refresh the saved request's cosmetic username suggestions without changing its creation context; empty body |
| DELETE | `/channel-bots/telegram-new/requests/{id}` | Cancel before provisioning |
| POST | `/channel-bots/telegram-new/claims/preview` | Preview `{code}` without mutation or Telegram API calls; return `{bot_username, expires_at}` |
| POST | `/channel-bots/telegram-new/claims/redeem` | Redeem `{code, label, target_org_id?}`; return HTTP 202 with the saved safe request response |
| POST | `/channel-bots/telegram-new/requests/{id}/connect` | Legacy browser completion: confirm `{telegram_bot_id, revision}` and finish/retry provisioning |
| POST | `/webhooks/channel/telegram-new/manager` | Authenticate manager updates with Telegram's secret header |

`auto_connect` defaults to false for existing API clients and older stored rows. Request responses include `auto_connect` and nullable `connection_error` (safe retry text). Website status progression is `waiting_telegram → waiting_bot → ready → provisioning → connected`; a redeemed claim enters at `ready`. Legacy requests include `waiting_consent` before `ready`. Preview has a separate per-actor limit of 30 requests per minute; redemption shares the existing five-per-minute creation limit.

`telegram_bot_id` is a decimal string in JSON requests and responses, and `revision` is an integer. For example, the connect body is `{"telegram_bot_id":"900","revision":6}`.

CLI browser handoff:

```sh
nyxid channel-bot register --platform telegram-new --managed
```

`telegram_bot_requests` stores request status, actor/destination IDs, bot setup identity, hashed challenge/consent values, revision, and expiry. Automatic requests additionally store the bound start update ID, attempt count, next retry time, and safe retry message. Only terminal requests that never started provisioning receive a TTL. Connected/deleted request provenance remains available for lifecycle handling. `telegram_managed_bot_events` stores the original provider creation time, bot setup provenance, the manager observation identifier, and management revisions. Provenance cannot be overwritten by a late creation event. No ordinary chat bodies or raw updates are stored.

`telegram_bot_claims` stores only the SHA-256 hash of a random 100-bit code (20 characters, grouped for manual entry), the manager/bot/creator IDs, observation identifier, expected initial management revision, creation and expiry times, delivery state, and redemption state. Secret-bearing models redact Debug output; handler responses project dedicated safe structs. Claims and requests use UUID string IDs and BSON dates. Pending claims have a cleanup TTL; redeemed claims retain their pin and request reference. No code, token, or chat body is logged or audited. Successful redemption emits metadata-only `telegram_bot_claim_redeemed`; successful connection uses the existing `channel_bot_created` audit.

The Telegram-first trust model is equivalent to pasting a BotFather token: the claim is bearer proof of the recorded creation, and the human NyxID session selects the account. No persistent Telegram-to-NyxID login identity is stored or consulted. Preview and initial redemption require matching creator, bot, manager observation, unretired provenance, and exactly the initial management revision. A missing initial confirmation returns a retryable conflict with no provider calls and no consumption. The first successful redemption transaction permanently pins actor, owner, and label and inserts the ready request before any token acquisition. A different actor gets a not-found-shaped response; a same-actor retry with the same destination and label recovers the saved in-flight request until claim expiry. A completed redemption conflicts. Expired or unknown codes have the same not-found response. Another active setup belonging to the actor conflicts without consuming the claim, and the page offers explicit resume/cancel actions. An active setup belonging to the Telegram creator in another account produces a separate explanation.

A redeemed request gets its own 15-minute retry window, bounded by creation plus 60 minutes, so a code redeemed near expiry can survive a transient provider failure. After pending bot insertion, the existing worker resumes saved credentials even after request/claim expiry. The worker still performs manager delivery checks before token acquisition and the registration transaction still enforces live identity, quota, provenance, and owner access. A claim is never reopened after provider provisioning begins.

For website-first automatic requests, the initiating authenticated action authorizes creation and connection together. The private start URL is a bearer handoff: its first private Telegram sender binds the request, and later senders cannot replace that identity. Completing creation after the named destination is shown accepts that connection. This is an intentional authorization change from the legacy flow and does not prove that the NyxID actor and Telegram sender share a preverified login identity. A creation must follow the bound start update, occur no earlier than request creation, and pass the same immutable creation-provenance and management checks as before. The worker rechecks the initiating person’s live destination access. Legacy rows retain separate private-sender, exact named-bot consent, and browser-confirmation gates; candidate identity remains hidden until ready. Telegram API errors exclude raw responses and credential-bearing URLs. The bot token and webhook secret use the existing envelope encryption.

Registration atomically checks active identity and owner quota before inserting. Both Telegram platform IDs share the same remote identity check. Pending bot insertion and the request's provisioning transition happen in one MongoDB transaction. The transaction also checks the expected initial management revision (or the revision approved in Telegram for a legacy request) and permanently marks that creation as claimed. Before acquiring a token, NyxID verifies the creation is at most 60 minutes old, belongs to the current manager observation period, and has no pending manager updates or Telegram-reported delivery error since creation. The observation start is saved only after the manager webhook is verified. Clearing and reconfiguring the manager starts a new observation period, so old provenance does not become eligible again. Pending manager updates cause a retryable refusal. A Telegram delivery error after creation disqualifies that creation for automatic connection, even after delivery recovers; create a new bot or use the current token through the Telegram bot token option. An update received after an error does not prove that every earlier management event was delivered. Per-child renewable leases serialize setup and deletion. A separate identity lease coordinates manager configuration with channel registration without blocking unrelated manual Telegram bots.

## Delivery diagnostics and recovery API

`POST /api/v1/channel-bots/telegram-new/requests/{id}/creation-link` requires the initiating human account, an empty body and the existing shared mutation limit of five requests per minute. It returns `{request, creation_url}` with `Cache-Control: no-store` and `Referrer-Policy: no-referrer`. No destination, agent, source, manager or redirect parameter is accepted. Issuance uses conditional transaction writes against the current request and live lifecycle rows; repeating it does not renew the deadline or creation boundary.

Request DTOs add optional `prompt_delivery` and advisory `can_open_creation_form`. Delivery includes an attempt UUID, phase (`instructions`/`keyboard`), outcome (`sending`/`accepted`/`rejected`/`unknown`), timestamps and optional bounded numeric HTTP/error/retry-after fields. A stopped `sending` attempt projects as `unknown` 45 seconds after the current phase’s `attempted_at`, using the same deadline as dispatch deduplication. Safe failure classes are `network`, `timeout`, `http_rejected`, `provider_rejected`, `invalid_response`, and `response_too_large`; safe reasons are `rate_limited`, `unauthorized`, `forbidden`, `bad_request`, `provider_unavailable`, and `unknown`. Raw Telegram descriptions, private payloads and token-bearing URLs are never persisted, returned or logged. Retry-after is diagnostic only. Calls use the application-configured HTTP client. Responses are streamed with a 1 MiB limit and 20-second call timeout. The application redirect policy refuses redirects only when the original URL has the production Telegram API origin (`https://api.telegram.org`, effective port 443) and a Bot API path (`/bot{credential}/{method}`); other origins retain the ordinary ten-redirect limit even when their paths have that shape.

An administrator investigating a missing button should verify the dedicated manager's numeric identity, `can_manage_bots`, ready webhook, observation period, allowed updates and pending/error state. Inspect the bounded delivery outcome separately from the actual named client/app/OS version. Reopening Telegram and explicit recovery retain the existing destination; creating another assistant or granting broad gateway roles is unnecessary.

## Deployment and staging validation

The prompt/context changes require a coordinated writer boundary. Pause new manager/request admission and drain old manager-webhook and creation-request writers before admitting new context-bearing requests or exposing recovery. Old binaries ignore both prompt deduplication metadata and modern hosted-context consumption fences. Upgrade every relevant API/webhook replica and creation worker, verify the serving versions, then resume this flow and release the frontend recovery controls. One upgraded replica does not establish these invariants. This is a release procedure; it introduces no environment variable or feature flag and authorizes no production action.

For rollback, hide the frontend recovery controls first, pause admission and drain in-flight prompt/request writers. Before old backend code resumes, finish or terminally cancel/expire pending context-bearing creation requests through the supported reviewed lifecycle. Settle or fence uncertain prompt attempts while preserving their observations. Retain request, deduplication, provenance, release and continuity records; never clear metadata to force another send. Issued Telegram form URLs remain remotely usable, so rollback must not reauthorize a closed request. Existing unbound claims retain their separate human redemption authority. Resume old code only after verifying that no modern pending request or uncertain dispatch can be processed by it. Do not delete or recreate remote bots; preserve the #1991 release-worker drain boundary.

Use the repository's existing transaction-capable MongoDB topology. Deploy all backend replicas with this version and drain old writers before configuring Telegram bot creation: older replicas do not participate in the new registration transaction fence. Startup installs the request, event, and claim indexes; MongoDB TTL alone does not release active requests. Reads, new initiation, and the automatic worker perform logical expiry cleanup. Upgrade backend replicas before releasing the new frontend: older backends reject the new request flag and cannot run the automatic worker. No migration upgrades old requests into automatic authorization. There are no new environment variables.

Deploy the updated frontend server configuration with the app: claim-link document responses need `Referrer-Policy: no-referrer` before any asset request, and request/referrer access logs must redact claim query values. The included Nginx template applies these rules even after SPA fallback; ordinary pages retain their existing referrer policy. Apply the same redaction at any upstream ingress/CDN or alternative hosting layer, because the initial document request necessarily carries the query parameter. The Vite development server applies the claim document header too.

Official API documentation was checked during implementation:

- [Managed bots](https://core.telegram.org/api/bots/managed-bots)
- [Managed bot creation links](https://core.telegram.org/api/links#managed-bot-creation-request-links)
- [Bot API](https://core.telegram.org/bots/api), including `KeyboardButtonRequestManagedBot`, `ManagedBotCreated`, `ManagedBotUpdated`, and `getManagedBotToken` (whose parameter is `user_id`, the child bot ID).

Local verification uses real MongoDB transactions and a simulated Telegram API. It does not establish Telegram client compatibility or actual ownership-event semantics. Before customer use, the operator must check:

- Manager capability and successful webhook delivery with a dedicated staging bot.
- Website-first native creation and automatic connection; Telegram-first `/start`, claim delivery, sign-in return, and one explicit Connect; inbound messages and agent replies on supported Telegram iOS, Android, and desktop clients.
- Whether creation emits exactly one initial management event and whether obtaining a token or configuring the child webhook emits another event. Additional events intentionally stop this first implementation.
- Confirm that the creation service message carries the original provider `date`, including on redelivery. Missing/old timestamps fail closed. Check creation-event timing and identity through a dropped browser session, cancelled/expired request, delayed webhook, duplicate event, and old-form completion after a new handoff. Verify legacy `/recover` separately.
- Token regeneration, management removal, and ownership transfer: observed changes must stop incoming messages and replies, including replies using old NyxID reply tokens.
- Interrupted manager save and interrupted child webhook setup; repeat saves/connection attempts must recover without a different bot or webhook secret.
- Existing webhook ownership checks, deletion, and recovery through the Telegram bot token option.

No real manager token was configured, no live Telegram bot was created, and no production deployment was performed as part of local implementation.

## Local verification record

Manager registration-recovery validation on 2026-09-23:

- All 634 Telegram/channel backend tests passed against an isolated MongoDB
  replica set; none failed or were ignored. The manager HTTP integration now
  uses signed access tokens and the human-only middleware for registration,
  recovery, route creation/listing, bot detail, child-creation requests, and
  deletion. Both personal and organization-owned connections run through the
  chat/reply/creation flow. A broken webhook must fail verification; restoring
  it recovers the same connection, label, and routes. Unauthorized callers are
  rejected, and channel deletion removes routes without removing the manager
  webhook. Separate regressions cover recovery at the bot limit and a failed
  initial registration that has already saved its connection.
- All 66 focused frontend tests and four desktop/mobile browser flows passed.
  Browser coverage includes fresh registration and failed-registration retry
  at 1440×1000 and 390×844, followed by routing, verification, and deletion.
- Backend/test Clippy passed with warnings denied. Rust formatting and diff
  whitespace checks passed.

The backend HTTP tests use simulated Telegram and agent endpoints. Browser
tests use the real frontend with NyxID API fixtures; they do not connect the
browser to the integration-test backend. These results do not establish live
Telegram behavior or deployment status.

Manager public-channel validation on 2026-09-20:

- All 59 Telegram-focused backend tests passed with an isolated MongoDB replica
  set and simulated Telegram/agent endpoints. A real local HTTP ingress/reply
  test interleaves private/group chat, exact/default routing, asynchronous
  replies, and bot creation. Regressions cover no owner delegation, reply-token
  isolation, reserved commands, claim redaction, nested setup content, live
  webhook verification, token rotation, failed readiness, and deletion.
- All 479 broader channel backend tests passed; none were ignored. This run
  overlaps the focused suite and checks existing adapters, routing, and replies.
- All 55 focused frontend tests and all three CLI channel-show tests passed.
  Desktop and mobile browser flows passed at 1440×1000 and 390×844, including
  registration, exact/public routing, wildcard rejection, Verify failure across
  reload, recovery, and deletion. TypeScript, the production frontend build,
  and changed-file ESLint passed. Full frontend lint retained 27 existing
  warnings outside the changed files and had no errors.
- Workspace Clippy passed for all targets with warnings denied; Rust formatting
  and diff whitespace checks passed.
- Fable was consulted on the design. Independent Astra review at xhigh closed
  all four findings after fixes and re-review: nested setup content, encoded
  claim links, stale health after token failure, and implicit wildcard routing.
  The final review reported no unresolved findings against the agreed spec.

These checks use simulated Telegram and browser API fixtures, not live Telegram
credentials. See [the implementation and acceptance record](TELEGRAM_MANAGER_CHANNEL_PLAN.md)
for the validation boundary and final completion status.

Inline-modal validation on 2026-09-16:

- The full frontend suite passed: 3,220 tests across 320 files. Modal coverage includes draft persistence, server-saved personal/org destination locking, request-ID resume, dismissal without cancellation, explicit cancellation, completion navigation, and manager unavailability. The unchanged `TelegramNew` tests also passed.
- Fifteen Playwright checks passed across Telegram creation, Telegram claims, X, and managed WhatsApp. Telegram creation rehydrates the modal after reload and a closed browser page at 390px and 1440px; checks also cover dismissal/resume, the pending bot detail link, platform switching, and scrolling to the final actions at a 700px viewport height. Both modal layouts and their scrolled states were visually inspected. Claim tests were unchanged.
- `npm run lint` passed with zero errors and the existing 27 warnings outside this change. The production build and `git diff --check` passed.

These checks used simulated API responses. No live Telegram bot was created, and no backend file was changed.

Open-chat completion validation on 2026-09-15: the existing webhook-to-connection regression passed against an isolated MongoDB replica set and WireMock after adding assertions for the creator's chat, the primary **Open your bot** URL, and the secondary **Bot settings** URL. Rust formatting and diff checks also passed. This focused follow-up did not rerun the full suites recorded below.

Telegram-first claim validation on 2026-09-15:

- All 40 Telegram-focused backend tests passed against an isolated MongoDB replica set and WireMock; none were skipped. Claim coverage includes immediate issuance before management confirmation, no provider calls on preview or failed provenance, code normalization and hashed storage, another human account selecting its destination, single-use pinning, concurrent redemption, both active-setup conflict cases, org write access and revocation, expiry, management/observation changes, recovery/rotation, saved-credential retries, and no claim for a bound website request. The near-expiry test proves a ready request can retry a pre-insertion provider failure after the claim expires.
- All 115 channel/Telegram frontend tests passed, including sign-in handoff consumption only after the user identity exists, StrictMode preview, manual entry, explicit redemption, unchanged draft on an uncertain redemption response, conflict cancellation, expiry, and account switching.
- The 26 existing auth, router, and public-path tests also passed after the login redirect change.
- Five Playwright checks passed: website-first and Telegram-first flows at 390px and 1440px, plus an actual sign-in redirect with API fixtures. Claim checks assert URL/history/storage removal, no secret referrers, preview before one Connect, and no auto-redemption. Both claim layouts were visually inspected.
- The production frontend build, targeted ESLint, Rust formatting, and diff checks passed. A real isolated Nginx process validated the production template’s syntax, claim-only document referrer policy through SPA fallback, ordinary-page policy, and request/referrer access-log redaction.

Telegram APIs and authentication were simulated for these local checks. No live bot was created and no deployment was performed.

Automatic connection validation on 2026-09-15:

- All 30 Telegram-focused backend tests passed against an isolated MongoDB replica set and WireMock; none were skipped. The run covers webhook-driven connection without consent/browser completion, concurrent workers, duplicate events, delayed management delivery, retry with the same saved credentials after expiry, revoked destination access, earlier/unbound creation events, legacy authorization, and suspended provisioning.
- All 104 channel-related frontend tests passed, including automatic status completion, popup fallback, saved-request reload, and discarding an outstanding handoff when the account changes.
- Browser checks passed at 390px and 1440px. They cover the single website action, two displayed steps, destination locking, launch renewal, closing/reopening the page, and server completion while the page is closed. The test rejects any browser `/connect` call in the new flow. Both layouts were visually inspected.
- TypeScript, the frontend production build, targeted ESLint, Rust formatting, and `git diff --check` passed.

These checks used simulated Telegram responses. No live Telegram bot was created and no deployment was performed. Earlier records below refer to the previous approval flow and do not certify the new authorization contract.

Copy and connected-step validation on 2026-09-14: all 23 Telegram-focused backend tests passed against an isolated MongoDB replica set and WireMock, including readable personal/org identity, HTML escaping, consent, and the return action. All 100 channel-related frontend tests passed. Telegram browser checks passed at 390px and 1440px in light and dark mode, including reload and reopening; the connected steps were visually reviewed. TypeScript, targeted ESLint, Rust formatting, and the frontend production build passed. These checks did not send messages to a live Telegram chat.

Historical standalone-page persistence validation on 2026-09-14 (before the modal replaced it): 100 channel-related frontend tests passed, along with 11 browser checks covering Telegram, X, and WhatsApp. Telegram was checked at 390px and 1440px: draft reload, saved destination locking, fresh launch for the same request, closing and reopening the browser page, resuming from Channel Bots, and returning after consent. TypeScript, targeted ESLint, and the frontend production build passed. Browser checks use simulated API responses and do not establish live Telegram client behavior.

Final integration validation on 2026-09-14, after rebasing onto `main` at `04c44f5b`:

- 17 focused backend tests passed with MongoDB 8.0 on an initialized local replica set and WireMock Telegram responses.
- 424 channel-related backend tests passed, including existing Telegram, managed WhatsApp, X OAuth/polling, channel handlers, relay replies, and registration behavior.
- 35 channel CLI tests passed, including the Telegram New browser link and refusal to prompt for a manual token. The committed CLI wizard bundle freshness test passed.
- The full frontend suite passed: 3,136 tests across 309 files. The subsequently added regression proving existing Telegram token setup remains separate also passed in the four-test platform suite.
- The frontend production build passed. ESLint completed with zero errors and 27 existing warnings outside the new flow. Workspace Clippy passed with warnings denied. Rust formatting and `git diff --check` passed.

Backend test builds used `CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0` because the full debug build exhausted local disk space. The database URI was supplied explicitly through `NYXID_TEST_DATABASE_URL`. No tests were skipped in the two backend runs above.

```sh
NYXID_TEST_DATABASE_URL='<local replica-set URI>' \
CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 \
cargo test --manifest-path backend/Cargo.toml --bin nyxid-server telegram_new

NYXID_TEST_DATABASE_URL='<local replica-set URI>' \
CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 \
cargo test --manifest-path backend/Cargo.toml --bin nyxid-server channel

CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 \
cargo test -p nyxid-cli commands::channel_bot
cargo test -p nyxid-cli --test wizard_bundle_freshness
CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 \
cargo clippy --workspace --all-targets -- -D warnings

npm test --prefix frontend
npm test --prefix frontend -- channel-platforms
npm run build --prefix frontend
npm run lint --prefix frontend
```


## Opted-in Platform BotFather

An administrator can convert a manager channel in **Admin → Platform BotFather**.
This durable opt-in replaces personal assistant routing with the closed native
onboarding guide. Existing manager channels without that opt-in retain the personal
behavior documented above. Converted or retired managers cannot return to personal
routing through Channel Bots, NyxBot linking, conversation setters or ownership transfer.

Platform profile controls require a live NyxID admin and first-party human session,
including reads. Clients use public onboarding, explicit Telegram account linking,
their own saved setup review, exact observed child review, independent customer
receipt test and activation. Guide funding uses an explicitly authorized sponsor
organization; customer runtime bills the approved client's personal execution payer.
No account credentials or private service inventory enter the guide.

Bare `/start` on an opted-in manager opens the onboarding journey; authorized native
creation challenges keep their existing workflow. Pausing the guide does not erase
native creation credentials or replace the shared manager webhook. Profile edits
advance authority generation and pause existing child replies until client review.
See [Platform BotFather](PLATFORM_BOTFATHER.md) for lifecycle, recovery and rollout.

### Full saved reply delivery

Manager personal replies and proactive NyxBot/automation posts deliver complete
text in order using the shared `channel_text::TextLimit` splitter and
`channel_reply_plan` planner. Telegram messages contain at most 4096 UTF-16 units;
Unicode scalars stay intact and paragraph, line and word boundaries are preferred.
The planner converts assistant Markdown to Telegram display text with explicit
per-message entities, so emphasis, links and code do not depend on parsing an
unfinished Markdown fragment. Native manager and proactive posts use the same
platform-specific limits (including Slack scalar and Lark JSON-byte accounting).

Authored post requests accept at most 32,768 characters of input. This input
limit is separate from the platform's single-message limit, so a post can still
require multiple provider messages. Saved manager replies and automation
results use the larger delivery bound below, with their saved thread as the
source for any overflow link.

New Discord/WhatsApp assistant text plans use renderer v2. URLs retain their
original bytes, with trailing sentence punctuation outside the URL. Discord
escapes only active literal syntax; unsafe masked-link targets become visible
label-plus-URL text. WhatsApp uses its native style markers and `label (URL)`;
unsafe literal markers use the smallest code span. Colliding backticks that its
documented code syntax cannot represent pass through unchanged. Formatting never
adds a refusal; URLs exceeding one message retain the existing split behavior.
New Slack assistant text plans use renderer v3. A plan uses rich text when
CommonMark-escaped `*`, `_` or `~` survives as display text outside code and
link labels. In such a plan, each part containing an escaped delimiter or
a literal backtick sends one `rich_text` block within the ordinary
40,000-scalar fallback text budget. Other parts use ordinary Slack text
formatting. The block retains authored styles, preformatted code and
supported HTTP, HTTPS and mailto links. Link labels retain their text and
style. Inline code inside a label is a text run and surrounding label
runs link to the authored destination. A wholly code label displays only its
code. Other unsupported destinations appear as visible text. Escaped
delimiters in bare URLs also trigger rich text. Bare URLs preserve CommonMark
character-reference decoding, and decoded whitespace ends the link.
Authored angle autolinks preserve their original bytes. Mention-like text
remains literal.

The block part also carries entity-escaped plain display text and
`mrkdwn: false`. Masked destinations appear once in that fallback text
and the fallback fits the ordinary 40,000-scalar budget. Under the same
delivery claim, an HTTP 200 Slack response with `ok: false` and
`invalid_blocks`, `invalid_blocks_format` or `msg_blocks_too_long` records
`slack_formatting_fallback` and sends the same text once without the block.
An uncertain response keeps the existing delivery fence. The fallback
applies to journaled assistant text. Raw sends, edits and upload captions
use their adapter contracts. For a plan without a surviving escape, literal
backticks still select whole-reply plain-text mode.

The journal pins the renderer version with its fingerprint and notice inputs.
An absent version means v1, retained only to finish recorded plans. New workers
resume each version's pending suffix without replaying accepted parts. An old
worker without the pinned renderer refuses its different fingerprint before claiming a part;
the recipient keeps the accepted prefix. Normal source-specific failure/recovery
reporting still applies. Never reset a journal to change its renderer.

Each text delivery is bounded to 64 messages, matching ordinary channel relay's
amplification bound. An oversized result sends 63 content messages and a final
plain notice linking the exact saved thread for the remainder. (Agent replies
through `/channel-relay/reply` follow a different rule: more than 64 parts fails
before sending; see [Complete IM replies](CHANNEL_COMPLETE_REPLIES.md#bounds-and-splitting).) Ordinary replies
contain their content without an automatic NyxID link. Chat-decidable action
requests retain their chat instructions; a pending action requiring web review
adds a link. Native attachment failures also explain where to find the item.

`channel_text_deliveries` stores UUID identities, source/owner IDs, immutable plan
hashes and ordered per-part attempt states and receipts. It stores no message
bodies, URLs, tokens or raw updates. Accepted parts are never replayed. Only a
proven unattempted part (including a documented Telegram 429 refusal) can retry;
a lost, malformed or timed-out provider response leaves the part uncertain and
fences the suffix. Manager recovery uses this evidence rather than treating an
entire multipart reply as one operation. Legacy dispatching rows keep their
single-attempt uncertainty semantics. Parent records retain confirmed prefix IDs
on refusal or uncertainty. Proactive tool results include `text_delivery` counts
for sent, uncertain, refused and unattempted parts. A fully delivered status
requires a confirmed receipt for every text part.

A [private workspace reminder](chat/14-guild.md#answering-workspace-asks)
can lose questions while a post waits. Only when every part remains
pending without a preparation claim and any retry delay has elapsed can
the worker atomically refuse the first part and record a single successor
plan for the same owner, occurrence and bound chat. The original key, hash
and receipts stay intact. Older workers see a refused first part. A sent,
sending or uncertain part prevents replacement.

Saved manager replies (personal, public and FAQ) and scheduled chat results keep
text parts `pending` while preparing. An additive preparation holds an exact
attempt and a 180-second MongoDB-time lease. Immediately before the first provider
effect, a transaction checks the live parent claim and changes that exact part to
`sending`. Reclaiming preparation fences a slow predecessor. Each later effect
still checks live authority; neither an accepted prefix nor an earlier authority
check authorizes the next part. The same attempt may perform the adapter's
existing documented-refusal fallback within a fixed 120-second send bound.

Existing manager and schedule workers recover only pending preparations. They
reload the saved reply and its pinned plan; no bodies enter the delivery journal.
Manager recovery waits for its existing two-minute stale-parent bound. Scheduled
results keep their existing six-minute parent lease and 30-minute retry window.
Receipt-less `sending`, old `dispatching` without multipart evidence, and ambiguous
provider outcomes stay terminal. Public-manager recovery keeps the original
expiry and authority and adds no transcript, link or readback surface. Ephemeral
command/signup output keeps its existing single-attempt behaviour.

The manager pins action-card IDs and media outcome counts, and proactive plans
pin numeric media-notice inputs. Concurrent initialization accepts the same ordered
card-ID snapshot; a different or malformed existing snapshot remains a conflict.
Deciding a card or revisiting an image claim
cannot alter a partially accepted plan. Live manager identity, binding generation,
Stop/revocation and destination authority are checked between provider effects.
Native receipt/token expiry remains an upper bound; each provider call is bounded.

Generated images and stored tool files use Telegram photo/document uploads and
the existing source/audience `nyxbot_image_deliveries_v2` claims, including legacy
claim reads across the owner's channel aliases. Manager uploads retain the same
Telegram content protection as private text replies. The loader checks owner,
conversation, turn, retention, MIME and size
before upload. New attachment claims retain a versioned, MongoDB-time preparation
lease until the first possible upload. A survivor reloads the existing private
saved result and current manager authority, then acquires the exact image attempt;
it does not replay parent text or alter its pinned media counts. This works even
if an older parent worker has already finished with a missing-media note. Public
manager replies gain no new content or readback surface. Ambiguous uploads are
never retried. Successful attachments have
no placeholder; only unavailable/unconfirmed items get a fallback note. The
turn's existing eight-attachment capture bound and media byte limit still apply.

This preparation change needs no operator action in an ordinary rolling update
from the multipart-capable build. Older writers ignore the additive lease, but
must still claim `pending -> sending` with their own attempt before sending; that
claim fences the preparing new writer. New writers never reclaim `sending`.
Rolling back to that build needs no data change and preserves accepted-prefix
and uncertainty barriers, but loses preparation recovery for its own new claims.

Upgrading from a build that predates multipart receipts still requires draining
manager/proactive writers and upgrading API replicas and workers together. Before
rolling back that far, stop/drain these writers and terminally fence unfinished
multipart parent/jobs; preserve the journals and v2 image claims. Do not delete a journal to force a resend. Text journals have no TTL so a
later retry cannot forget acceptance; owner deletion purges them. Existing v1
image rollout and sunset requirements remain in force.

## Telegram forwarding and secure pairing

Personal NyxBot supervisor ledger-write reviews use the separate
[originating-owner DM contract](chat/09-nyxbot-orchestrator.md#personal-supervisor-ledger-write-review-2605).
An original verified owner message in that exact bot/chat may answer the
request-specific `yes write-<code>` or `no write-<code>`. Forwarded, edited,
unknown or bot input cannot decide it. This path is independent of the Telegram
notification/approval bot and of manager setup/creation authority. A complete
review must be confirmed delivered before its code can authorize a write.
Gateway-native delivery requires a distinct side-message occurrence; a provider
without that capability keeps the existing Approvals route when no review was
sent. Unknown or partial delivery never opens a fallback decision path.

A linked personal manager accepts forwarded text, captions, quotes, hidden links,
and Telegram file handles, including media attached to an external reply. The
owner's question stays separate from quoted JSON reference data. Original files
are downloaded through the authenticated Telegram adapter and stored encrypted
with the owner turn in the same transaction. The adapter enforces the configured
media limit and Telegram's 20 MiB aggregate payload bound, with at most eight
successfully attached files per turn. Owner file ingestion requires the existing
per-person `assistant:channel-media` flag, which defaults off and resolves for the
bound owner (including manager personal runtimes). With the flag off, the text
and gateway descriptions still reach the turn with a note that files are not
shared; no Telegram file download occurs. Enable it only after upgrading all
NyxID replicas; disabling it stops new Telegram file ingestion without dropping
text turns. No CMA update is required for NyxID's own file ingestion.

Each Telegram fetch shares the process-wide 192 MiB byte budget with browser
uploads, other channel downloads and managed attachment egress. It reserves
twice the payload limit through extraction/encryption, starts with the smaller
declared-size/4 MiB limit, and releases that reservation before one full-limit
retry. Budget waits are bounded to one second; cancellation releases permits.
Oversized, unsupported, unavailable, rate-limited or excess files produce a
bounded count/reason note. Successful sibling files and the forwarded text
continue into the owner turn, including when every file fails.
Images and supported documents use the existing extraction path. Other files
remain available in full; unsupported audio/video is not represented as having
been transcribed. A `t.me` URL alone does not grant Bot API access to the source
message: use Telegram's Forward action to supply the content.

Forwarded, quoted, edited, bot-originated and unverified input cannot pair an
account or decide a pending action. Native manager controls consume proofs before
any agent call; fallback input removes pairing proofs and claim codes, including
those in link metadata and quotes. The manager's embedded setup messages are never
used as agent context. Relay metadata stores original-message eligibility and
attachment handles; raw provider updates remain ephemeral.

Telegram-destined turns receive per-turn guidance to fit one 4,096-character
message unless the user asks for long or complete output. The guidance uses the
same UTF-16 budget as delivery, covers manager personal replies and channel or
automation destinations, and never authorizes truncation: longer replies still
split losslessly. App-only turns and stable instructions receive no Telegram
length preference.

NyxID provisions Telegram NyxBot gateway channels with `nyxid_relay` sources.
Their callback text and attachment list match the sending message's own
Telegram fields, preserving the existing gateway verifier contract. NyxID's
metadata record keeps that exact own-file prefix followed by unique
`external_reply` file handles. NyxBot recovers eligibility and the complete file
list from the authenticated message/bot/route-key/sender binding, even when the
gateway sends no `telegram_input` envelope. Callback download indexes keep their
original positions. Quoted files do not add gateway envelope attachments or
change the message type; a text-only external reply remains admissible with
gateway media disabled. The gateway's existing `CMAEG_MEDIA_ENABLED=true` setting
is needed for the sending message's own top-level media.

When the gateway refuses an authorized message's own media, the bot replies to
that message in its original chat and Telegram topic. The English notice reads
“I couldn’t process this attachment here. Please resend the relevant details as
text.” NyxBot uses the chat's fixed-notice language when configured. The notice
contains only this text and starts no assistant turn.
[Delivery and replay rules](CHANNEL_EVENT_GATEWAY.md#telegram-media-refused-at-gateway-ingress-3026)

Known demo limitation: on `nyxid_relay` gateway channels, NyxBot receives the
gateway's plain text plus `relay_input`'s authenticated original-message flag and
own/quoted file handles. Forward-origin names, quote/external-reply text and
hidden link URLs are **not available** there. The product owner accepted this gap;
NyxID adds no body persistence and makes no CMA change. Forwarded/quoted or
unverified input still cannot authorize card, pairing or control decisions.
The [forwarding follow-up](plans/2026-10-21-cma-telegram-forwarding-followup.md)
tracks the gateway envelope needed to close the gap and the five deferred demo
review items (F2, F3, F5, F7, F8).

Native gateway Telegram sources without a sealed `telegram_input` envelope use
plain text and cannot make card, pairing or control decisions. NyxID does not
create those sources, so this fail-closed compatibility behavior does not block
NyxID-managed channels. The optional [CMA forwarding follow-up](plans/2026-10-21-cma-telegram-forwarding-followup.md)
describes the missing rich input for both relay and native sources, plus gateway
rendering of quoted files; the demo ships with the stated limitation. The manager's direct Telegram path is
independent of the gateway media setting.

After `/login` (or `/link` for personal access), review the account in NyxID and
choose **Open Telegram to finish**. It opens a new tab/window so this review page
keeps polling and shows completion. Telegram sends a purpose-specific `/start`
payload. It must come from the same original private sender and manager; browser
approval alone grants no chat authority. A **Copy** button supplies the equivalent
`/confirm P-…` command. `/check` reports pending approval, waiting confirmation,
linked or expired status, and never completes pairing. The review page polls
until completion or expiry. Telegram may require its own Start prompt.

The older onboarding-only flow has the same return-button and copy experience,
using a separate fresh `O-…` proof generated after browser approval. The initiation
code is never accepted as return proof. On opted-in managers, `/onboarding` starts
this separate flow; on legacy guides use `/link`. Their `/check` or `/status`
reports onboarding status only. Review links use fragments, are removed before
analytics/router startup, and survive login in this tab's session storage. Legacy
query links are redacted in frontend access/referrer logs. A reload after approval
cannot recover the one-time return proof; start a fresh review if it is lost.

## Multiple Telegram managers

The existing **Platform Credentials → Telegram — bot creation** entry remains the
default and requires no data migration. In **Admin → Platform bots → Telegram
managers**, a first-party human administrator can add additional BotFather tokens.
Each remote bot must have bot management enabled. Connect its channel and prepare
its shared bot profile as for the default manager. A deployment supports up to
100 configured managers, including the default.

Each additional manager has a distinct encrypted credential row, verification
secret, observation identity and webhook at
`/api/v1/webhooks/channel/telegram-new/manager/{numeric_bot_id}`. The default
continues using the existing route without a suffix. Authentication, recovery,
creation verification and delivery always resolve the selected identity. Repairing
one token preserves its webhook secret and observation; it cannot replace another
manager. Clear an additional manager from its reviewed admin control only after
removing its active channel/children and finishing or cancelling its setup requests.
Claim redemption and manager removal share the manager configuration lease.

Upgrade all API replicas, callbacks and workers before adding managers or using
fresh onboarding proofs. Older binaries ignore additional credential rows and
cannot serve their scoped routes or child recovery; they also accept the old
onboarding proof contract. Keep old binaries out of serving/restart paths. Before
rollback, pause managers, drain deliveries and expire pending pairing requests;
use a compatible binary that enforces the new proof and credential boundaries.
Do not rewrite scoped rows into the default provider to force compatibility.

## Telegram #2045/#1974 live acceptance record

The [retained source-review signoff](plans/2026-10-27-telegram-signoff.md) records the historical review snapshot and preserved evidence locations. Local HTTP, MongoDB and browser fixtures do not establish Telegram client rendering or creation-event semantics. L1 (named supported client creation), L2 (same intended specialist, owner link and an actual unique-message reply), and L3 (same-account/source live retry/recovery) remain **OPEN**. No live account, token, remote bot creation or production message was used for this implementation. Deployment and live effects require their own authorized destination and version checks.

## Setup status and `/start` recovery (#2257)

A payload-bearing `/start` resolves the current launch hash within the receiving
manager's identity. A repeated command keeps the original sender and creation
boundary. Bare `/start` resumes pending creation or consent, reports saved
connection progress/completion, and preserves an opted-in manager's normal
public/personal entry. It never offers another unbound creation keyboard for a
completed or cancelled request. Forwarded/quoted controls cannot bind a setup.

The manager and the authenticated web request projection share a live explanation:

| Reason | Meaning and recovery |
| --- | --- |
| `expired` | Request or hosted authority expired; start a new setup. |
| `completed` | The request or tracked link completed; review the saved bot or open the agent. |
| `cancelled` | Request or tracked link cancelled; start a new setup. |
| `superseded` | Launch link replaced or captured destination retargeted; use the current setup link. |
| `missing` | Unknown/invalid launch or removed request/context; start a new setup. |
| `account_mismatch` | A different Telegram sender already bound the setup; use that original account or start your own. |
| `manager_changed` | Saved manager identity/observation is no longer ready; review setup. |
| `access_changed` | Initiating account no longer has destination access; review access in NyxID. |
| `context_changed` | Captured agent, source, watch or reviewed platform authority closed; review setup. |
| `in_progress` | A saved bot is awaiting connection; check status without creating another bot. |
| `suspended` | Telegram management changed; review the saved connection. |
| `retry` | A concurrent change prevented admission; check current status and reopen Telegram. |

Replies contain direct browser links built with `AssistantPage` for checking
status, starting a new setup and, when authorized, opening the saved
agent. Mismatched senders and revoked owners receive only generic destinations,
never another account's request/agent identifiers. These links grant no authority.
The additive `setup_notice` response explains unavailable context even when the
underlying request still has its original `waiting_bot` status; it does not
rewrite terminal events or authorize a replacement destination. Older browser
clients ignore this field. Existing persisted status enums remain unchanged.

Launch renewal retains at most four previous SHA-256 hashes, indexed by manager,
only to recognize replaced links. They cannot bind or resume a request. Old
replicas ignore this optional metadata; launches renewed by old replicas, older
hashes beyond the bound and TTL-deleted requests can only report `missing`.
Server diagnostics log one fixed reason code, request UUID, saved status and
sender-match boolean per recovery reply; no challenges, tokens, content, labels
or URLs are logged. Existing `config.same_base_url` callback checks continue to
accept configured API aliases and reject unrelated hosts.


## Username suggestions (#2239)

Saved setups offer three usernames derived from the saved bot label using ASCII
letters and digits, with separators normalized to underscores. Names without an
ASCII stem use `nyx`; numeric stems get a `nyx_` prefix. Each suggestion appends a
six-hex suffix and `_bot`, keeping the entire name within 5–32 characters and
starting with a letter. The original Unicode bot name remains unchanged in the
Telegram `name` parameter and native creation keyboard. No transliteration
package is added.

The initial suggestions are deterministic per request. **Regenerate username**
changes only an optional cosmetic `username_seed`; it does not renew expiry,
change the sender/start boundary, increment the authority revision, or replace
the account, bot name, captured link/watch, or target agent. Both the manager
message and eligible web setup offer two alternative usernames. Every native
creation keyboard and generated form URL uses the same suggestion function.
Telegram-first creation without a saved request gets a fresh neutral suggestion
batch; its regeneration button cannot bypass a subsequently bound request or an
opted-in platform-manager route.

The manager's instruction message now has **Open creation form**, two **Use
@username** URL buttons, and **Regenerate username**, alongside the existing
separate native **Create bot** keyboard. Legacy/platform-bound flows retain their
existing form-access restrictions; they can refresh suggestions without gaining
a direct form recovery URL. Callback regeneration verifies the manager's original
private message, matching sender/request, current cosmetic seed, live setup
fences, and a five-per-minute sender/manager limit. Stale buttons only acknowledge;
forwarded, quoted and mismatched controls cannot change or disclose a setup.

`POST /api/v1/channel-bots/telegram-new/requests/{id}/regenerate-username` is a
human-only, empty-body action using the existing shared five-per-minute mutation
limit and private response headers. Its response is the existing request DTO
with additive `username_suggestions` (three strings). The creation-link response
adds three `{username, creation_url}` alternatives while retaining `creation_url`
as the primary. Opening an alternative still uses the existing live issuance
fences. The browser discards stale results after account/context/expiry or
suggestion changes and clears cached form links on regeneration.

The official Telegram Bot API documents `suggested_username` for
`KeyboardButtonRequestManagedBot` but exposes no managed-bot username availability
precheck. Suggestions are **not verified available**: Telegram checks uniqueness
in its creation form. The UI states the format, uniqueness requirement and lack
of a check. A short suffix reduces collisions but does not guarantee availability;
users can select an alternative, regenerate, or edit the name in Telegram.

Compatibility is additive: absent seeds derive initial suggestions from the
request ID; older replicas ignore the cosmetic seed, and older clients ignore the
new response fields. New clients accept responses without suggestions and keep
the existing creation control. An old backend may still suggest its old name or
not support regeneration; no authorization/identity format changes or writer
drain are required for this cosmetic enhancement. Existing creation-authority
rollout requirements above still apply. No setup secrets, usernames, labels or
seed values are added to logs or audit.

## Assistant Markdown and formatting refusals (#2317 / #2310)

NyxID-owned Telegram replies use CommonMark display text plus native Telegram
entities. Headings become bold; code retains literal content; lists retain
readable markers. Offsets and budgets count UTF-16 units. Fitting entities stay
whole at boundaries; oversized spans become independent continuation entities.
The shared `channel_reply_plan` / `channel_text` planner owns splitting.

A definite HTTP 400, `ok:false`, code 400 entity-parsing refusal can retry the
same rendered text once with entities removed. This stays inside the original
part claim. Before fallback, metadata-only receipts record
`telegram_formatting_fallback`; channel health retains the same notice separately
from a terminal error. Manager retry after a confirmed rate refusal remembers
plain-text fallback. Timeout, malformed response and 5xx never trigger fallback.
A final definite refusal stops the suffix with an incomplete delivery, retaining
accepted prefix IDs. A bound non-guest NyxBot relay event also gets an idempotent
notice in its saved thread. Execution completion remains separate from delivery.

Gateway `nyxid_relay` text is still rendered by CMA before returning to NyxID.
CMA must send original unescaped CommonMark to the explicit
`/api/v1/channel-relay/reply/commonmark`, `/thread-reply/commonmark`, or
`/reply/update/commonmark` endpoint. Authentication and receipt semantics match
the corresponding ordinary endpoint. Keep routing metadata; do not
supply `entities` or `parse_mode` with CommonMark. Old replicas return 404 at
these paths, with no send; never retry on the old path after an uncertain send.
Legacy relay text is not heuristically unescaped. Legacy public wire payloads remain unchanged, including the historical
Markdown default: this base ignores metadata.parse_mode. The new contract does
not silently reinterpret an external caller's syntax. Formatting opt-in changes
only rendered text and entities, not the existing request controls: manager
sends keep numeric chat IDs, protected content and disabled previews; relay and
proactive sends keep string chat IDs and their existing thread/reply fields.
Edits keep only chat/message IDs and text or caption plus formatting. The legacy
adapter's ignored `reply_markup`, `reply_parameters` and preview metadata remain
ignored; CommonMark does not add new keyboard or preview behavior.
Until CMA adopts this contract, its escaped gateway output can still show raw
Markdown/backslashes; this NyxID change alone does not close that production case.

Rendering changes preserve logical keys, immutable hashes and attempt fences.
A changed plan under an existing key fails closed rather than restarting a
prefix. Drain in-flight manager/proactive rows and writers before switching
renderer versions and before rollback, as required by the multipart contract
above. Mixed binaries may refuse a changed plan; they must never delete/rekey
receipts or replay a sending/uncertain part. No new environment variable.
