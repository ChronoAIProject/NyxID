/** Product events use the authenticated NyxID relay and its live consent gate.
 * No vendor SDK, replay, autocapture, anonymous identity or persistent event queue.
 */
import { apiClient } from './api-client';
import { useAuthStore } from '@/stores/auth-store';
import type { UiEvent } from './telemetry-schema';
import { hasWebPageviewDenial, useConsentStore } from '@/stores/consent-store';
import { clearPageviewSession, pageviewSession, type WebPageviewSessionOffer } from './web-pageview-session';
import type { WebPageviewRoute } from './web-pageview-routes';

let configured = false;
let webPageviewsOffered = false;
let actorId: string | null = null;
let generation = 0;
let admissions = 0;
let pageviewOrder = 0;
const MAX_ADMISSIONS = 16;

export function isDntActive(): boolean {
  if (typeof navigator === "undefined") return false;
  if ((navigator as Navigator & { globalPrivacyControl?: boolean }).globalPrivacyControl === true) return true;
  // Modern browsers: navigator.doNotTrack
  const nav = (navigator as Navigator & { msDoNotTrack?: string }).doNotTrack;
  if (nav === "1" || nav === "yes") return true;
  // Legacy IE/old Edge: navigator.msDoNotTrack
  const ms = (navigator as Navigator & { msDoNotTrack?: string }).msDoNotTrack;
  if (ms === "1") return true;
  // Non-standard Firefox-era fallback
  const win = (
    typeof window !== "undefined" ? (window as Window & { doNotTrack?: string }) : null
  )?.doNotTrack;
  if (win === "1" || win === "yes") return true;
  return false;
}

const SENSITIVE_PATH_PATTERNS: RegExp[] = [
  /^\/nyxbot\/link(?:\/|$)/,
  /^\/onboarding\/link(?:\/|$)/,
  /^\/connect\/bot\/[^/]+/,
  /^\/login\/(?:device|agent-key|code)(?:\/|$)/,
  /\/verify-email\/[^/]+/,
  /\/reset-password\/[^/]+/,
  /\/oauth\/callback/,
  /^\/channel-bots\/meta-callback(?:\/|$)/,
  /^\/oauth-complete$/,
  /\/approve\/[^/]+/,
];

export function isSensitivePath(path: string): boolean {
  return SENSITIVE_PATH_PATTERNS.some((pattern) => pattern.test(path));
}

function isSensitiveCurrentPage(): boolean {
  return typeof window !== 'undefined' && isSensitivePath(window.location.pathname);
}

export function isTelemetryActive(): boolean {
  const device = useConsentStore.getState();
  return configured && actorId !== null && device.accountId === actorId && device.enabled
    && !isDntActive() && !isSensitiveCurrentPage();
}

export interface InitTelemetryArgs {
  dsn: string | null | undefined;
  host?: string | null;
  shareBack?: boolean;
  webPageviewsOffered?: boolean;
  consent: boolean;
}

export function initTelemetry(args: InitTelemetryArgs): void {
  configured = args.consent && Boolean(args.dsn?.trim() || args.shareBack);
  webPageviewsOffered = args.webPageviewsOffered === true;
}

export function isWebPageviewOffered(): boolean {
  return webPageviewsOffered;
}

/** Local identity only; the server authenticates every admission and capture. */
export function identify(userId: string): void {
  if (actorId === userId) return;
  if (actorId) clearPageviewSession();
  generation++;
  actorId = userId || null;
}

export function reset(): void {
  if (actorId) clearPageviewSession();
  generation++;
  actorId = null;
  configured = false;
  webPageviewsOffered = false;
}

export function disableTelemetry(): void {
  clearPageviewSession();
  generation++;
  configured = false;
}

interface RelayPermission {
  account_id: string;
  enabled: boolean;
  revision: string;
  web_pageview_session?: WebPageviewSessionOffer;
  web_pageviews?: { enabled: boolean; revision: string | null };
}

/** Bounded ephemeral work. Every event obtains its own fresh consent revision. */
function relay(event: UiEvent | WebPageviewRoute): Promise<void> {
  if (!isTelemetryActive() || admissions >= MAX_ADMISSIONS) return Promise.resolve();
  const accountId = actorId!;
  const epoch = generation;
  const {
    revision: deviceRevision, epoch: deviceEpoch, pendingWebPageviewChoice, webPageviewGeneration,
  } = useConsentStore.getState();
  const isPageview = 'route' in event;
  if (isPageview && (pendingWebPageviewChoice !== null || hasWebPageviewDenial(accountId))) return Promise.resolve();
  const order = isPageview ? ++pageviewOrder : undefined;
  const requestOptions = {
    analyticsOnly: true,
    ...(isPageview && { referrerPolicy: 'no-referrer' as const }),
  };
  admissions++;
  return (async () => {
    const guard = () => {
      const current = useConsentStore.getState();
      if (generation !== epoch || current.revision !== deviceRevision
          || !isTelemetryActive() || actorId !== accountId
          || (isPageview && (!webPageviewsOffered || current.pendingWebPageviewChoice !== null || current.webPageviewGeneration !== webPageviewGeneration
            || hasWebPageviewDenial(accountId)))
          || useAuthStore.getState().user?.id !== accountId) throw new Error('Analytics authority changed');
    };
    guard();
    const permission = await apiClient<RelayPermission>(
      '/users/me/preferences/analytics', {
        ...requestOptions, authorityGuard: guard,
        ...(isPageview && { headers: { 'X-NyxID-Web-Pageview': '1' } }),
      },
    );
    guard();
    if (permission.account_id !== accountId || !permission.revision) return;
    if (!permission.enabled) {
      clearPageviewSession();
      return;
    }

    let payload;
    if ('route' in event && order !== undefined) {
      const choice = permission.web_pageviews;
      if (!choice?.enabled || !choice.revision) {
        clearPageviewSession();
        return;
      }
      const session = pageviewSession(permission.web_pageview_session, accountId, deviceEpoch, order);
      if (!session) return;
      payload = { name: 'web.page_view', props: { ...event, session, pageview_revision: choice.revision } };
    } else {
      payload = event;
    }
    await apiClient('/users/me/analytics/events', {
      ...requestOptions, method: 'POST', authorityGuard: guard,
      body: { account_id: accountId, revision: permission.revision, event: payload },
    });
  })().catch(() => {
    // Analytics is optional. Never fall back to direct vendor delivery.
  }).finally(() => { admissions--; });
}

export function capture(event: UiEvent): Promise<void> {
  return relay(event);
}

export function capturePageview(route: WebPageviewRoute): Promise<void> {
  return webPageviewsOffered ? relay(route) : Promise.resolve();
}

/** Error text and stacks may contain credentials; no raw exception forwarding. */
export function captureException(err: unknown): void {
  void err;
  // Operational/security errors remain in their dedicated reporting paths.
}
