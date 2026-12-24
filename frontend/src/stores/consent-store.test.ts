import { describe, it, expect, beforeEach, vi } from "vitest";

const STORAGE_KEY = "nyxid.telemetry_consent";

/**
 * These tests verify that the Settings → Privacy toggle actually
 * persists to localStorage — i.e. that flipping it is NOT cosmetic.
 * Without this, a toggle OFF would "work" inside a single page load
 * and then silently revert on reload, because `main.tsx` reads
 * `consentEnabled` from the same store at boot.
 *
 * happy-dom 20.x ships a stub `localStorage` without the Storage API
 * methods (it expects a `--localstorage-file` path to enable full
 * persistence). We back it with a plain in-memory map so the zustand
 * `persist` middleware has something real to read and write. This is
 * the same behavior as a browser's volatile localStorage within one
 * session, which is exactly what we need to verify.
 */

function installInMemoryLocalStorage() {
  const store = new Map<string, string>();
  const impl: Storage = {
    get length() {
      return store.size;
    },
    clear() {
      store.clear();
    },
    getItem(key: string) {
      return store.has(key) ? store.get(key)! : null;
    },
    key(index: number) {
      return Array.from(store.keys())[index] ?? null;
    },
    removeItem(key: string) {
      store.delete(key);
    },
    setItem(key: string, value: string) {
      store.set(key, String(value));
    },
  };
  Object.defineProperty(globalThis, "localStorage", {
    value: impl,
    configurable: true,
    writable: true,
  });
}

async function loadFreshStore() {
  // Reset the module graph so the `persist` middleware re-runs its
  // hydration from whatever is currently in localStorage. Simulates a
  // full page reload for the purpose of this test.
  const { useConsentStore } = await import("./consent-store");
  return useConsentStore;
}

beforeEach(() => {
  // Start each test from a known-clean slate: fresh in-memory storage
  // AND a reset module graph so the store's `persist` middleware
  // re-initializes from the empty storage.
  installInMemoryLocalStorage();
  sessionStorage.clear();
  vi.resetModules();
});

describe("pending web pageview withdrawal", () => {
  it("keeps only the affected account denied after reload until withdrawal is acknowledged", async () => {
    const store = await loadFreshStore();
    store.getState().bindAccount("pageview-a");
    store.getState().setConsent(true);
    const browserChoice = localStorage.getItem("nyxid.telemetry_consent.v3.pageview-a");
    store.getState().setPendingWebPageviewChoice(false);
    expect(localStorage.getItem("nyxid.web_pageviews_off.pageview-a")).toBe("off");
    expect(localStorage.getItem("nyxid.telemetry_consent.v3.pageview-a")).toBe(browserChoice);
    vi.resetModules();
    const reloaded = await loadFreshStore();
    reloaded.getState().bindAccount("pageview-b");
    reloaded.getState().setConsent(true);
    expect(reloaded.getState()).toMatchObject({ pendingWebPageviewChoice: null, enabled: true });
    reloaded.getState().bindAccount("pageview-a");
    expect(reloaded.getState()).toMatchObject({ pendingWebPageviewChoice: false, enabled: true });
    reloaded.getState().setPendingWebPageviewChoice(null);
    expect(reloaded.getState().pendingWebPageviewChoice).toBeNull();
    expect(localStorage.getItem("nyxid.web_pageviews_off.pageview-a")).toBeNull();
  });

  it("fences cross-tab offers without changing the browser usage grant", async () => {
    const store = await loadFreshStore();
    store.getState().bindAccount("pageview-cross-tab");
    store.getState().setConsent(true);
    const before = store.getState();
    const key = "nyxid.web_pageviews_off.pageview-cross-tab";
    localStorage.setItem(key, "off");
    // A delayed notification must reflect the current record on disk.
    window.dispatchEvent(new StorageEvent("storage", { key, newValue: null }));
    expect(store.getState()).toMatchObject({
      pendingWebPageviewChoice: false,
      webPageviewGeneration: before.webPageviewGeneration + 1,
      revision: before.revision,
      enabled: true,
    });
  });

  it("does not invent a withdrawal when storage is unreadable", async () => {
    const store = await loadFreshStore();
    const blocked = () => { throw new Error("unreadable"); };
    store.getState().bindAccount("pageview-readable");
    store.getState().setConsent(true);
    const tab = vi.spyOn(sessionStorage, "getItem").mockImplementation(blocked);
    try {
      store.getState().bindAccount("pageview-readable");
      expect(store.getState()).toMatchObject({ pendingWebPageviewChoice: null, enabled: true });
      const local = vi.spyOn(localStorage, "getItem").mockImplementation(blocked);
      try {
        store.getState().bindAccount("pageview-readable");
        expect(store.getState()).toMatchObject({ pendingWebPageviewChoice: null, enabled: false });
      } finally { local.mockRestore(); }
    } finally { tab.mockRestore(); }
  });

  it("clears a shared persistent denial only after observing removal on disk", async () => {
    const store = await loadFreshStore();
    const key = "nyxid.web_pageviews_off.pageview-retry-tab";
    store.getState().bindAccount("pageview-retry-tab");
    store.getState().setConsent(true);
    store.getState().setPendingWebPageviewChoice(false);
    window.dispatchEvent(new StorageEvent("storage", { key, newValue: null }));
    expect(store.getState().pendingWebPageviewChoice).toBe(false);
    const original = localStorage.getItem.bind(localStorage);
    const blocked = vi.spyOn(localStorage, "getItem").mockImplementation((item) => {
      if (item === key) throw new Error("unreadable");
      return original(item);
    });
    localStorage.removeItem(key);
    try {
      window.dispatchEvent(new StorageEvent("storage", { key, newValue: null }));
      expect(store.getState().pendingWebPageviewChoice).toBe(false);
    } finally { blocked.mockRestore(); }
    window.dispatchEvent(new StorageEvent("storage", { key, newValue: null }));
    expect(store.getState()).toMatchObject({ pendingWebPageviewChoice: null, enabled: true });
  });

  it("falls back to tab storage across reload when local storage rejects the denial", async () => {
    const store = await loadFreshStore();
    store.getState().bindAccount("pageview-storage");
    store.getState().setConsent(true);
    const blocked = vi.spyOn(localStorage, "setItem").mockImplementation(() => { throw new Error("blocked"); });
    try {
      store.getState().setPendingWebPageviewChoice(false);
      vi.resetModules();
      const reloaded = await loadFreshStore();
      reloaded.getState().bindAccount("pageview-storage");
      expect(reloaded.getState()).toMatchObject({ pendingWebPageviewChoice: false, enabled: true });
      reloaded.getState().setPendingWebPageviewChoice(null);
      expect(reloaded.getState().pendingWebPageviewChoice).toBeNull();
    } finally { blocked.mockRestore(); }
  });

  it("keeps the active tab denied when both stores reject the write", async () => {
    const store = await loadFreshStore();
    store.getState().bindAccount("pageview-no-storage");
    store.getState().setConsent(true);
    const denied = () => { throw new Error("blocked"); };
    const local = vi.spyOn(localStorage, "setItem").mockImplementation(denied);
    const tab = vi.spyOn(sessionStorage, "setItem").mockImplementation(denied);
    try {
      store.getState().setPendingWebPageviewChoice(false);
      store.getState().bindAccount("pageview-no-storage");
      expect(store.getState()).toMatchObject({ pendingWebPageviewChoice: false, enabled: true });
      window.dispatchEvent(new StorageEvent("storage", { key: "nyxid.web_pageviews_off.pageview-no-storage", newValue: null }));
      expect(store.getState().pendingWebPageviewChoice).toBe(false);
    } finally {
      tab.mockRestore();
      local.mockRestore();
    }
  });
});

describe("account-bound device restrictions", () => {
  it("same-account binding preserves pending work only when the stored choice is unchanged", async () => {
    const store = await loadFreshStore();
    store.getState().bindAccount("account-a");
    store.getState().setConsent(false, 1, { markAsked: false });
    const revision = store.getState().revision;
    store.getState().bindAccount("account-a");
    expect(store.getState().revision).toBe(revision);
    localStorage.setItem("nyxid.telemetry_consent.v3.account-a", JSON.stringify({ enabled: false, asked: true }));
    store.getState().bindAccount("account-a");
    expect(store.getState().revision).toBeGreaterThan(revision);
    const changed = store.getState().revision;
    store.getState().bindAccount("account-b");
    store.getState().bindAccount("account-a");
    expect(store.getState().revision).toBeGreaterThan(changed);
  });

  it.each([false, true])("temporary denial preserves acknowledgement across reload (already answered=%s)", async (answered) => {
    const store = await loadFreshStore();
    store.getState().bindAccount("account-a");
    if (answered) store.getState().setConsent(true);
    store.getState().setConsent(false, 1, { markAsked: false });
    expect(store.getState()).toMatchObject({ enabled: false, asked: answered });
    vi.resetModules();
    const reloaded = await loadFreshStore();
    reloaded.getState().bindAccount("account-a");
    expect(reloaded.getState()).toMatchObject({ enabled: false, asked: answered });
  });

  it("failed temporary denial does not invent an answer during rebind or storage sync", async () => {
    const store = await loadFreshStore();
    const { syncConsentStorage } = await import("./consent-store");
    store.getState().bindAccount("account-a");
    const blocked = vi.spyOn(localStorage, "setItem").mockImplementation(() => { throw new Error("blocked"); });
    store.getState().setConsent(false, 1, { markAsked: false });
    store.getState().bindAccount("account-b");
    store.getState().bindAccount("account-a");
    syncConsentStorage();
    expect(store.getState()).toMatchObject({ enabled: false, asked: false, persistenceError: true });
    blocked.mockRestore();
    store.getState().setConsent(false);
    syncConsentStorage();
    expect(store.getState()).toMatchObject({ enabled: false, asked: true, persistenceError: false });
  });

  it("defaults off and refuses an unbound opt-in", async () => {
    const store = await loadFreshStore();
    store.getState().setConsent(true);
    expect(store.getState().enabled).toBe(false);
    expect(store.getState().asked).toBe(false);
  });

  it("does not transfer a choice between accounts or to a signed-out session", async () => {
    const store = await loadFreshStore();
    store.getState().bindAccount("account-a");
    store.getState().setConsent(true);
    store.getState().bindAccount("account-b");
    expect(store.getState()).toMatchObject({ enabled: false, asked: false });
    store.getState().setConsent(false);
    store.getState().bindAccount("account-a");
    expect(store.getState()).toMatchObject({ enabled: true, asked: true });
    store.getState().bindAccount(null);
    expect(store.getState()).toMatchObject({ enabled: false, asked: false });
    store.getState().bindAccount("account-b");
    expect(store.getState()).toMatchObject({ enabled: false, asked: true });
  });

  it("reload preserves choices but never a live identity or active opt-in", async () => {
    const store = await loadFreshStore();
    store.getState().bindAccount("account-a");
    store.getState().setConsent(true);
    const persisted = JSON.parse(localStorage.getItem("nyxid.telemetry_consent.v3.account-a")!);
    expect(persisted).toEqual({ enabled: true, asked: true, policy: 1, epoch: expect.stringMatching(/^[0-9a-f]{32}$/) });
    vi.resetModules();
    const reloaded = await loadFreshStore();
    expect(reloaded.getState()).toMatchObject({ accountId: null, enabled: false });
    reloaded.getState().bindAccount("account-b");
    expect(reloaded.getState().enabled).toBe(false);
    reloaded.getState().bindAccount("account-a");
    expect(reloaded.getState()).toMatchObject({ enabled: true, epoch: persisted.epoch });
    reloaded.getState().setConsent(false);
    reloaded.getState().setConsent(true);
    expect(reloaded.getState().epoch).not.toBe(persisted.epoch);
  });

  it("discards historical unbound positives instead of assigning them", async () => {
    localStorage.setItem(STORAGE_KEY, JSON.stringify({ version: 1, state: { enabled: true, asked: true } }));
    const store = await loadFreshStore();
    store.getState().bindAccount("account-a");
    expect(store.getState()).toMatchObject({ enabled: false, asked: false });
  });

  it("clears only this account's restriction", async () => {
    const store = await loadFreshStore();
    store.getState().bindAccount("account-a"); store.getState().setConsent(true);
    store.getState().bindAccount("account-b"); store.getState().setConsent(false);
    store.getState().clearConsent();
    expect(store.getState()).toMatchObject({ enabled: false, asked: false });
    store.getState().bindAccount("account-a");
    expect(store.getState().enabled).toBe(true);
  });
});

it("external sync is read-only and stale events cannot re-enable or overwrite a newer withdrawal", async () => {
  const store = await loadFreshStore();
  const { consentStorageKey, syncConsentStorage } = await import("./consent-store");
  store.getState().bindAccount("account-a"); store.getState().setConsent(true);
  const key = consentStorageKey("account-a");
  const positive = localStorage.getItem(key)!;
  const off = JSON.stringify({ enabled: false, asked: true });
  localStorage.setItem(key, off);
  const write = vi.spyOn(localStorage, "setItem");
  const remove = vi.spyOn(localStorage, "removeItem");
  const revision = store.getState().revision;
  window.dispatchEvent(new StorageEvent("storage", { key, newValue: positive }));
  expect(store.getState().enabled).toBe(false);
  expect(localStorage.getItem(key)).toBe(off);
  expect(store.getState().revision).toBeGreaterThan(revision);
  syncConsentStorage();
  expect(write).not.toHaveBeenCalled(); expect(remove).not.toHaveBeenCalled();
  store.getState().bindAccount("account-b"); store.getState().setConsent(true);
  expect(localStorage.getItem(key)).toBe(off);
  store.getState().bindAccount("account-a");
  expect(store.getState().enabled).toBe(false);
});

it("withdrawal then regrant before an event is processed still invalidates pending work", async () => {
  const store = await loadFreshStore();
  const { consentStorageKey } = await import("./consent-store");
  store.getState().bindAccount("account-a"); store.getState().setConsent(true);
  const revision = store.getState().revision;
  const key = consentStorageKey("account-a");
  const positive = localStorage.getItem(key)!;
  localStorage.setItem(key, JSON.stringify({ enabled: false, asked: true }));
  localStorage.setItem(key, positive);
  window.dispatchEvent(new StorageEvent("storage", { key, newValue: positive }));
  expect(store.getState().enabled).toBe(true);
  expect(store.getState().revision).toBeGreaterThan(revision);
  localStorage.setItem(key, "invalid");
  window.dispatchEvent(new StorageEvent("storage", { key, newValue: positive }));
  expect(store.getState().enabled).toBe(false);
});

it.each(["set", "remove"])("failed negative %s remains sticky across rebind and external sync until successful explicit opt-in", async (operation) => {
  const store = await loadFreshStore();
  const { syncConsentStorage } = await import("./consent-store");
  store.getState().bindAccount("account-a"); store.getState().setConsent(true);
  const method = operation === "set" ? "setItem" : "removeItem";
  const blocked = vi.spyOn(localStorage, method).mockImplementation(() => { throw new Error("storage blocked"); });
  if (operation === "set") store.getState().setConsent(false); else store.getState().clearConsent();
  expect(store.getState().enabled).toBe(false);
  store.getState().bindAccount("account-b"); store.getState().bindAccount("account-a");
  syncConsentStorage(); expect(store.getState().enabled).toBe(false);
  blocked.mockRestore();
  syncConsentStorage(); expect(store.getState().enabled).toBe(false);
  store.getState().setConsent(true); expect(store.getState().enabled).toBe(true);
});

it("reports persistence failure, keeps account denial isolated, and clears error on retry", async () => {
  const store = await loadFreshStore(); store.getState().bindAccount("a"); store.getState().setConsent(true);
  const original = localStorage.setItem;
  localStorage.setItem = () => { throw new Error("blocked"); };
  store.getState().setConsent(false);
  expect(store.getState()).toMatchObject({ enabled: false, persistenceError: true });
  store.getState().bindAccount("b"); expect(store.getState().persistenceError).toBe(false);
  store.getState().bindAccount("a"); expect(store.getState().persistenceError).toBe(true);
  localStorage.setItem = original; store.getState().setConsent(false);
  expect(store.getState()).toMatchObject({ enabled: false, persistenceError: false });
  expect(JSON.parse(localStorage.getItem("nyxid.telemetry_consent.v3.a")!)).toEqual({
    enabled: false, asked: true, policy: 1, epoch: expect.stringMatching(/^[0-9a-f]{32}$/),
  });
});

it("legacy bound choices read as policy one and updated acknowledgement survives reload", async () => {
  localStorage.setItem("nyxid.telemetry_consent.v3.a", JSON.stringify({enabled:true,asked:true}));
  let store=await loadFreshStore();store.getState().bindAccount("a");expect(store.getState().policy).toBe(1);
  store.getState().setConsent(true,2);vi.resetModules();store=await loadFreshStore();store.getState().bindAccount("a");expect(store.getState().policy).toBe(2);
});
