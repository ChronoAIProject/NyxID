---
title: Sign up & sign in
description: Create a NyxID account with Google, GitHub, or Apple, and find Assistant and Studio.
---

NyxID is available as a hosted service at `https://nyx.chrono-ai.fun` (no setup required) or self-hosted via Docker. This page covers the hosted path. For self-host, bring up the stack first — see the self-host setup guide — then use the sign-in methods your administrator enabled.

## Create an account

Hosted sign-up is open. You can register without an invite code.

1. Open the [hosted registration page](https://nyx.chrono-ai.fun/register).
2. Choose **Google**, **GitHub**, or **Apple** and sign in with that provider.

On a self-hosted instance, enter an invite code if prompted. If the instance offers email and password registration, follow its email verification instructions.

## Sign in

Return visits: open **[nyx.chrono-ai.fun](https://nyx.chrono-ai.fun)** and use the same sign-in method you registered with. NyxID keeps your session alive with a rotating refresh token (7-day TTL). When the session expires you are redirected back to the login page.

### Forgot password

For a hosted account, reset your password with the provider you used to sign in. On instances with email and password sign-in enabled, click **Forgot password** on the NyxID login page. NyxID sends a reset link to your registered email address. The link is single-use and expires after 1 hour.

## Assistant and Studio at a glance

After sign-in you land in **Assistant**. If you started from a protected page or an OAuth/consent flow, sign-in resumes that requested destination instead. An explicit visit to `/dashboard` returns you to **Studio**.

Use **Open Studio** in the Assistant account menu to manage services and developer settings. Studio's left sidebar groups these features by area:

| Sidebar item | What you do there |
|---|---|
| **AI Services** | Add external API credentials (OpenAI key, GitHub PAT, etc.) and create Agent Keys for your tools. |
| **Approvals** | Review pending approval requests and active grants for gated services. |
| **Organizations** | Create or join an org to share credentials with your team. |
| **Notifications** | Link Telegram and configure push notification preferences for approvals. |
| **Settings** | Profile, email, password, MFA, and active sessions. |
| **Developer** | Register OAuth clients (developer apps) to add "Sign in with NyxID" to your own apps. |
| **Admin** | (Admins only) User management, audit log, service catalog, OAuth clients. |

In Studio, the **AI Services** page manages connections and keys. It has two tabs:

- **External Services** — your external API credentials stored and encrypted by NyxID. Each entry is a `UserService` that the proxy resolves by slug.
- **Agent Keys** — scoped `nyx_...` keys you hand to your AI tools. These are NyxID-native keys; they never contain the underlying external secret.

## Two kinds of key — do not mix them up

| Term | What it is | Looks like |
|---|---|---|
| **External service credential** | A real third-party API key (e.g. OpenAI `sk-...`). NyxID stores this encrypted and injects it into proxied requests. | `sk-proj-...`, `ghp_...` |
| **NyxID Agent Key** | A scoped key your tools use to call NyxID. NyxID resolves the underlying credential server-side. | `nyx_...` or `nyxid_ag_...` |

Your AI tool (Claude Code, Cursor, n8n) authenticates to NyxID with a `nyx_...` key. It never sees the external credential.

## Next steps

Once your account is set up, follow [Your first connection](/docs/web/getting-started/first-connection) to add an external service and make your first proxied API call.
