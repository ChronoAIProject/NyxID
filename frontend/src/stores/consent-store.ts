/** Device restrictions belong to one account and only narrow server permission.
 * Each account has its own storage record: stale tabs cannot overwrite another
 * account's choice by saving an old aggregate snapshot. Legacy unbound opt-ins
 * are deliberately not imported. Binding and external synchronization never write.
 */
import { create } from 'zustand';

type Choice = { enabled: boolean; asked: boolean; policy?: 1|2; epoch?: string };
const OFF: Choice = { enabled: false, asked: false, policy: undefined, epoch: undefined };
// A failed withdrawal must not be undone by rereading an older disk opt-in.
// Only a successful explicit positive write clears this in-memory denial.
const failedDenials = new Map<string, Choice>();
const persistenceFailures = new Set<string>();
const pendingPageviewChoices = new Map<string, boolean>();
export const consentStorageKey = (accountId: string) => `nyxid.telemetry_consent.v3.${encodeURIComponent(accountId)}`;
const pageviewDenialKey = (accountId: string) => `nyxid.web_pageviews_off.${encodeURIComponent(accountId)}`;

/** This record can only narrow permission for this account on this browser. */
export function hasWebPageviewDenial(accountId: string): boolean {
  const key = pageviewDenialKey(accountId);
  try {
    if (localStorage.getItem(key) !== null) return true;
  } catch {
    return true;
  }
  try {
    return sessionStorage.getItem(key) !== null;
  } catch {
    return true;
  }
}

function pendingPageviewChoice(accountId: string | null): boolean | null {
  if (!accountId) return null;
  return hasWebPageviewDenial(accountId) ? false : pendingPageviewChoices.get(accountId) ?? null;
}

function writePageviewDenial(accountId: string) {
  const key = pageviewDenialKey(accountId);
  try {
    localStorage.setItem(key, 'off');
  } catch {
    try { sessionStorage.setItem(key, 'off'); } catch { /* The in-memory denial still applies. */ }
  }
}

function removePageviewDenial(accountId: string) {
  const key = pageviewDenialKey(accountId);
  try { localStorage.removeItem(key); } catch { /* Keep the restriction if cleanup fails. */ }
  try { sessionStorage.removeItem(key); } catch { /* Keep the restriction if cleanup fails. */ }
}
function readChoice(accountId: string | null): Choice {
  if (!accountId) return OFF;
  const failedDenial = failedDenials.get(accountId);
  if (failedDenial) return failedDenial;
  try {
    const value: unknown = JSON.parse(localStorage.getItem(consentStorageKey(accountId)) ?? 'null');
    if (value && typeof value === 'object' && 'enabled' in value && 'asked' in value
        && typeof value.enabled === 'boolean' && typeof value.asked === 'boolean')
      return {
        enabled: value.enabled,
        asked: value.asked,
        policy: 'policy' in value && value.policy === 2 ? 2 : 1,
        epoch: 'epoch' in value && typeof value.epoch === 'string' ? value.epoch : undefined,
      };
  } catch { /* Missing, blocked or corrupt storage fails closed. */ }
  return OFF;
}
export interface ConsentState extends Choice {
  revision: number;
  persistenceError: boolean;
  accountId: string | null;
  pendingWebPageviewChoice: boolean | null;
  webPageviewGeneration: number;
  setPendingWebPageviewChoice(choice: boolean | null): void;
  bindAccount(accountId: string | null): void;
  setConsent(enabled: boolean, policy?: 1|2, options?: { markAsked?: boolean }): void;
  clearConsent(): void;
}
export const useConsentStore = create<ConsentState>((set, get) => ({
  accountId: null, ...OFF, revision: 0, persistenceError: false,
  pendingWebPageviewChoice: null,
  webPageviewGeneration: 0,
  setPendingWebPageviewChoice(choice) {
    const { accountId, webPageviewGeneration } = get();
    if (!accountId) return;
    if (choice === null) {
      if (get().pendingWebPageviewChoice === false) removePageviewDenial(accountId);
      pendingPageviewChoices.delete(accountId);
    } else {
      pendingPageviewChoices.set(accountId, choice);
      if (!choice) writePageviewDenial(accountId);
    }
    set({ pendingWebPageviewChoice: pendingPageviewChoice(accountId), webPageviewGeneration: webPageviewGeneration + 1 });
  },
  bindAccount(accountId) {
    const state = get();
    const choice = readChoice(accountId);
    const persistenceError = !!accountId && persistenceFailures.has(accountId);
    const pending = pendingPageviewChoice(accountId);
    // Routine profile refreshes preserve in-flight consent when the account
    // and its device choice are unchanged. Real choices and storage events
    // still invalidate pending work, even on withdraw/regrant cycles.
    if (accountId === state.accountId && choice.enabled === state.enabled
        && choice.asked === state.asked && choice.policy === state.policy && choice.epoch === state.epoch
        && persistenceError === state.persistenceError) {
      if (pending !== state.pendingWebPageviewChoice) {
        set({ pendingWebPageviewChoice: pending, webPageviewGeneration: state.webPageviewGeneration + 1 });
      }
      return;
    }
    set({
      accountId,
      persistenceError,
      ...choice,
      revision: state.revision + 1,
      pendingWebPageviewChoice: pending,
    });
  },
  setConsent(enabled, policy = 1, options) {
    const { accountId, asked } = get();
    if (!accountId) return;
    // A temporary denial while an account choice is saving is not an answer.
    const choice = {
      enabled,
      asked: options?.markAsked === false ? asked : true,
      policy,
      epoch: Array.from(globalThis.crypto.getRandomValues(new Uint8Array(16)),
        (byte) => byte.toString(16).padStart(2, '0')).join(''),
    };
    try { localStorage.setItem(consentStorageKey(accountId), JSON.stringify(choice)); }
    catch { /* An unsaved opt-in must not appear durable. Withdrawal still wins. */
      const denied = { ...choice, enabled: false };
      failedDenials.set(accountId, denied);
      persistenceFailures.add(accountId);
      set({ ...denied, persistenceError: true, revision: get().revision + 1 });
      return;
    }
    persistenceFailures.delete(accountId);
    if (enabled) failedDenials.delete(accountId);
    else if (failedDenials.has(accountId)) failedDenials.set(accountId, choice);
    set({ ...choice, persistenceError: false, revision: get().revision + 1 });
  },
  clearConsent() {
    const { accountId } = get();
    if (accountId) { try { localStorage.removeItem(consentStorageKey(accountId)); } catch { failedDenials.set(accountId, OFF); persistenceFailures.add(accountId); } }
    set({ ...OFF, persistenceError: !!accountId && persistenceFailures.has(accountId), revision: get().revision + 1 });
  },
}));

/** Read the latest record, not StorageEvent.newValue: events may arrive after a
 * newer withdrawal. Even a withdrawal/regrant already processed by another tab
 * invalidates pending admissions. Zustand here has no persistence middleware.
 */
export function syncConsentStorage(): void {
  const state = useConsentStore.getState();
  useConsentStore.setState({ ...readChoice(state.accountId), revision: state.revision + 1 });
}
if (typeof window !== 'undefined') {
  window.addEventListener('storage', (event) => {
    const { accountId, webPageviewGeneration } = useConsentStore.getState();
    if (event.key === null || (accountId && event.key === consentStorageKey(accountId))) syncConsentStorage();
    if (event.key === null || (accountId && event.key === pageviewDenialKey(accountId))) {
      useConsentStore.setState({
        pendingWebPageviewChoice: pendingPageviewChoice(accountId),
        webPageviewGeneration: webPageviewGeneration + 1,
      });
    }
  });
}
