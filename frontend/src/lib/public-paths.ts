/**
 * Routes that render before the browser session check completes.
 *
 * `/cli/pair` and `/login/device` must preserve their query strings until
 * their pages can route through login. The exact OAuth popup routes must boot
 * immediately so opener severance and completion broadcasting do not depend
 * on an authenticated NyxID session. Do not broaden them to `/oauth/*`; those
 * paths belong to NyxID's backend IdP surface.
 */
export function isPublicPath(path: string): boolean {
  const websitePath = path.replace(/\/$/, "") || "/";
  return (
    path === "/" || path === "/zh" || path.startsWith("/zh/") || path === "/start" ||
    [
      "/nyxbot",
      "/solutions",
      "/how-it-works",
      "/security",
      "/agents",
      "/integrations",
      "/pricing",
      "/contact",
    ].includes(websitePath) ||
    /^\/solutions\/[^/]+$/.test(websitePath) ||
    /^\/credits\/offers\/[^/]+$/.test(websitePath) ||
    path === "/activity" ||
    path === "/activity/" ||
    path === "/login" ||
    path === "/register" ||
    path === "/testing" ||
    path === "/testing/welcome" ||
    path === "/nyxbot/onboarding" ||
    path === "/nyxbot/link" ||
    path === "/onboarding" ||
    path === "/onboarding/link" ||
    path === "/privacy" ||
    path === "/terms" ||
    path === "/data-deletion" ||
    path === "/blog" ||
    path.startsWith("/blog/") ||
    path === "/docs" ||
    path.startsWith("/docs/") ||
    path.startsWith("/preview/") ||
    path.startsWith("/error") ||
    path.startsWith("/oauth-consent") ||
    path === "/oauth-complete" ||
    path === "/channel-bots/meta-callback/messenger" ||
    path === "/channel-bots/meta-callback/instagram" ||
    path === "/oauth-launching" ||
    path === "/cli-auth" ||
    path === "/cli/pair" ||
    path === "/login/device" ||
    path === "/login/agent-key"
  );
}
