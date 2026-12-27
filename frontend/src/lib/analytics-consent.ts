import { apiClient } from './api-client';
import { disableTelemetry } from './telemetry';
import { useAuthStore } from '@/stores/auth-store';
import { hasWebPageviewDenial, useConsentStore } from '@/stores/consent-store';
import { clearPageviewSession } from './web-pageview-session';
import { translateUi } from '@/i18n/use-ui-translation';

export interface AnalyticsConsent {
  current_policy_version?: string;
  diagnostics_offered?: boolean;
  diagnostics_status?: "available" | "consent_required" | "not_offered" | "unknown";
  diagnostics_available?: boolean;
  policy_version?: string | null;
  /** Account-level acknowledgement of the one-time consent prompt. */
  prompt_seen?: boolean;
  enabled: boolean;
  changed_at: string | null;
  revision: string;
  account_id: string;
  web_pageviews?: WebPageviewPreference;
}

export interface WebPageviewPreference {
  account_id: string;
  enabled: boolean;
  revision: string | null;
}

export function webPageviewDisclosure() {
  return translateUi("To see which pages people use, NyxID sends standard page names to PostHog and groups visits into sessions linked to your account. Private IDs, searches, form data and full links are excluded. The choice applies to browsers where you allow usage analytics.");
}

export function accountGuard(accountId: string): () => void {
  return () => {
    if (useAuthStore.getState().user?.id !== accountId) {
      throw new Error('Account changed; try again from the current account.');
    }
  };
}

/** Display state only. Event admission must obtain a fresh revision per event. */
export async function readAnalyticsConsent(accountId: string): Promise<AnalyticsConsent> {
  const result = await apiClient<AnalyticsConsent>('/users/me/preferences/analytics', {
    analyticsOnly: true, authorityGuard: accountGuard(accountId),
  });
  if (result.account_id !== accountId) throw new Error('Account preference response did not match.');
  return result;
}

/** A deliberate choice changes account permission and this device's restriction. */
export async function saveAnalyticsConsent(accountId: string, enabled: boolean, acknowledged: 1|2 = 1): Promise<AnalyticsConsent> {
  const guard = accountGuard(accountId);
  guard();
  // Failed withdrawal must still stop this device immediately. Opt-in waits for
  // durable acknowledgement and cannot inherit a previous account's preference.
  if (!enabled || !useConsentStore.getState().enabled || useConsentStore.getState().accountId !== accountId || acknowledged !== 2) {
    useConsentStore.getState().setConsent(false, useConsentStore.getState().policy ?? 1, { markAsked: false });
    disableTelemetry();
  }
  const revision = useConsentStore.getState().revision;
  const intentGuard = () => {
    guard();
    if (useConsentStore.getState().revision !== revision) {
      throw new Error('Analytics choice changed; try again from the current settings.');
    }
  };
  const policy = acknowledged === 2 && (await readAnalyticsConsent(accountId)).current_policy_version === "2" ? 2 : 1;
  intentGuard();
  const result = await apiClient<AnalyticsConsent>('/users/me/preferences/analytics', {
    method: 'PUT', body: { account_id: accountId, enabled, ...(policy === 2 ? { policy_version: "2" } : {}) }, authorityGuard: intentGuard,
  });
  intentGuard();
  if (result.account_id !== accountId || result.enabled !== enabled) throw new Error('Account preference response did not match.');
  useConsentStore.getState().setConsent(enabled && result.enabled, policy);
  const current = useAuthStore.getState().user;
  if (current?.id === accountId && current.profile_config) {
    useAuthStore.setState({
      user: {
        ...current,
        profile_config: { ...current.profile_config, analytics: { prompt_seen: true } },
      },
    });
  }
  return result;
}

export async function saveWebPageviewConsent(
  accountId: string,
  enabled: boolean,
  expectedRevision: string | null,
): Promise<WebPageviewPreference> {
  const guard = accountGuard(accountId);
  guard();
  const choice = useConsentStore.getState();
  if (choice.accountId !== accountId) throw new Error('Analytics account changed');
  if (enabled && (choice.pendingWebPageviewChoice === false || hasWebPageviewDenial(accountId))) {
    throw new Error('Retry the pending web pageview withdrawal first');
  }
  // Silence this browser's pageviews during the write, including a withdrawal
  // that cannot reach the server. Other analytics keep their own permission.
  choice.setPendingWebPageviewChoice(enabled);
  clearPageviewSession();
  const { webPageviewGeneration } = useConsentStore.getState();
  const intentGuard = () => {
    guard();
    const current = useConsentStore.getState();
    if (current.revision !== choice.revision || current.webPageviewGeneration !== webPageviewGeneration
        || (enabled && hasWebPageviewDenial(accountId))) {
      throw new Error('Web pageview choice changed');
    }
  };
  const saved = await apiClient<WebPageviewPreference>('/users/me/preferences/analytics/web-pageviews', {
    method: 'PUT',
    body: { account_id: accountId, enabled, expected_revision: expectedRevision },
    analyticsOnly: true,
    signal: AbortSignal.timeout(5_000),
    authorityGuard: intentGuard,
  });
  intentGuard();
  if (saved.account_id !== accountId || saved.enabled !== enabled || !saved.revision) {
    throw new Error('Web pageview response did not match');
  }
  useConsentStore.getState().setPendingWebPageviewChoice(null);
  return saved;
}
