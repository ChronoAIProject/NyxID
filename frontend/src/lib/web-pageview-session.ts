const STORAGE_KEY = "nyxid.web_pageview_session.v1";
const MAX_IDLE_MS = 30 * 60 * 1000;
const MAX_AGE_MS = 24 * 60 * 60 * 1000;
const MAX_CLOCK_SKEW_MS = 30 * 1000;
const SESSION_TOKEN = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\.[0-9a-f]{64}$/;

export interface WebPageviewSessionOffer {
  token: string;
  epoch: string;
}

interface StoredSession extends WebPageviewSessionOffer {
  accountId: string;
  deviceEpoch: string | undefined;
  lastPageview: number;
}

let memorySession: StoredSession | undefined;
let latestOrder = 0;

function issuedAt(token: string): number {
  return parseInt(token.slice(0, 8) + token.slice(9, 13), 16);
}

function readSession(): StoredSession | undefined {
  if (memorySession) return memorySession;
  try {
    const value = JSON.parse(sessionStorage.getItem(STORAGE_KEY) ?? "null") as Partial<StoredSession> | null;
    if (typeof value?.token === "string" && SESSION_TOKEN.test(value.token)
      && typeof value.epoch === "string" && typeof value.accountId === "string"
      && (value.deviceEpoch === undefined || typeof value.deviceEpoch === "string")
      && typeof value.lastPageview === "number" && Number.isSafeInteger(value.lastPageview)) {
      return value as StoredSession;
    }
  } catch {
    // Blocked or corrupt storage limits reuse to the current document.
  }
}

export function clearPageviewSession(): void {
  memorySession = undefined;
  try {
    sessionStorage.removeItem(STORAGE_KEY);
  } catch {
    // An unavailable store cannot grant permission.
  }
}

export function pageviewSession(
  offer: WebPageviewSessionOffer | undefined,
  accountId: string,
  deviceEpoch: string | undefined,
  order: number,
): string | undefined {
  if (typeof offer?.token !== "string" || !SESSION_TOKEN.test(offer.token)
    || typeof offer.epoch !== "string" || !/^[0-9a-f]{64}$/.test(offer.epoch)) {
    return undefined;
  }

  // The UUIDv7 just issued by NyxID gives us server time. Keep the latest
  // observed pageview time across small clock differences between replicas.
  const now = issuedAt(offer.token);
  const previous = readSession();
  const sameEpoch = previous && previous.accountId === accountId && previous.epoch === offer.epoch
    && previous.deviceEpoch === deviceEpoch;
  // Concurrent admissions can complete in reverse order. Keep the newer
  // session for the same authority, and never replace a successor epoch.
  if (order < latestOrder) return sameEpoch ? previous.token : undefined;
  latestOrder = order;
  const idle = sameEpoch ? now - previous.lastPageview : 0;
  const reuse = sameEpoch && previous.lastPageview >= issuedAt(previous.token)
    && idle >= -MAX_CLOCK_SKEW_MS && idle < MAX_IDLE_MS
    && now - issuedAt(previous.token) < MAX_AGE_MS;
  const token = reuse ? previous.token : offer.token;
  const lastPageview = reuse ? Math.max(previous.lastPageview, now) : now;

  memorySession = { token, epoch: offer.epoch, accountId, deviceEpoch, lastPageview };
  try {
    sessionStorage.setItem(STORAGE_KEY, JSON.stringify(memorySession));
  } catch {
    // Best-effort persistence, with memory-only grouping for this document.
  }
  return token;
}
