import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { createSessionCoordinator } from "../../lib/auth/sessionCoordinator";
import { deferred, hookHarness } from "../assistant/assistantHookTestHarness";

for (const status of [400, 401, 403, 503]) {
  test(`delayed restore composes real refresh ${status} with session invalidation`, async () => {
    const storage = new Map<string, string>();
    const gate = deferred<void>();
    let delayed = false;
    let account: string | null = null;
    let epoch = 0;
    let refreshes = 0;
    let now = 0;
    let timerId = 0;
    const timers = new Map<number, { due: number; run: () => void }>();
    const coordinator = createSessionCoordinator({
      getItemAsync: async (key) => {
        if (delayed) await gate.promise;
        return storage.get(key) ?? null;
      },
      setItemAsync: async (key, value) => { storage.set(key, value); },
      deleteItemAsync: async (key) => { storage.delete(key); },
    }, () => {});
    const session = { accessToken: randomUUID(), refreshToken: randomUUID(), accessTokenExpiresAt: 0, userId: "account" };
    await coordinator.persist(session);
    delayed = true;
    const sessionStore = {
      authSessionGeneration: coordinator.generation,
      peekStoredAuthSession: coordinator.peek,
      loadStoredAuthSession: coordinator.load,
      persistAuthSession: coordinator.persist,
      clearStoredAuthSession: coordinator.clear,
      commitRefreshedAuthSession: coordinator.commitRefresh,
    };
    const h = hookHarness<{ props: { value: { isRestoring: boolean; isAuthenticated: boolean } } }>({
      "react/jsx-runtime": { jsx: (type: unknown, props: unknown) => ({ type, props }) },
      "react-native": { AppState: { currentState: "active", addEventListener: () => ({ remove() {} }) } },
      "@tanstack/react-query": { useQueryClient: () => ({ clear() {}, cancelQueries: async () => {} }) },
      "../../lib/crashReporting/runtime": { crashLifecycle: null },
      "../../lib/auth/sessionStore": sessionStore,
      "../auth/sessionStore": sessionStore,
      "../../lib/auth/authAccount": { getAuthAccountId: () => account, setAuthAccountId: (id: string | null) => { account = id; } },
      "../../lib/auth/authEpoch": { advanceAuthEpoch: () => { epoch++; } },
      "../auth/authEpoch": { getAuthEpoch: () => epoch },
      "../../lib/notifications/pushNotifications": {
        capturePushLogout: async () => ({ registration: null }),
        activatePushAfterLogin: async () => {}, deactivatePushOnLogout: async () => {},
      },
      "../../lib/notifications/approvalRefreshSignal": { clearPendingApprovalRefreshSignal() {} },
      "../../lib/env": { ALLOWED_EMAILS: [], isEmailAllowed: () => true },
      "../../lib/telemetry": Object.fromEntries(["reset", "identify", "shutdownTelemetry", "initTelemetry", "readExpoTelemetryConfig"].map(key => [key, () => {}])),
      "../../lib/consent": { useMobileConsent: () => ({ enabled: false, isHydrated: true }) },
      "./baseUrl": { buildApiUrl: (path: string) => `https://api.example.test${path}` },
      "expo-constants": { __esModule: true, default: { expoConfig: { version: "test" } } },
      "expo/fetch": { fetch: () => { throw new Error("Unexpected stream transport"); } },
      "../analyticsConsentState": { analyticsDeviceHeaders: () => ({}), analyticsConsentState: { getSnapshot: () => ({ accountId: account }) } },
    }, {
      __DEV__: false, process: { env: {} }, Headers,
      setTimeout: (run: () => void, delay: number) => {
        const id = ++timerId; timers.set(id, { due: now + delay, run }); return id;
      },
      clearTimeout: (id: number) => timers.delete(id),
      fetch: async (url: string) => {
        assert.ok(url.endsWith("/auth/refresh"));
        refreshes++;
        return Response.json({ error: status === 503 ? "unavailable" : "unauthorized" }, { status });
      },
    });
    const http = h.load(fileURLToPath(new URL("../../lib/api/http.ts", import.meta.url)));
    h.mock("../../lib/api/http", { ...http, revokeSessionAfterLogout: async () => true });
    const { AuthSessionProvider } = h.load(fileURLToPath(new URL("./AuthSessionContext.tsx", import.meta.url))) as {
      AuthSessionProvider: (props: { children: null }) => ReturnType<typeof h.value>;
    };
    h.mount(() => AuthSessionProvider({ children: null }));
    try {
      await h.settle();
      now = 6500;
      for (const [id, timer] of [...timers]) {
        if (timer.due <= now) { timers.delete(id); timer.run(); }
      }
      await h.settle();
      assert.equal(h.value().props.value.isRestoring, true);
      assert.equal(refreshes, 0);
      gate.resolve();
      await h.settle();
      assert.equal(refreshes, 1);
      assert.equal(h.value().props.value.isRestoring, false);
      assert.equal(h.value().props.value.isAuthenticated, status === 503);
      const retained = await coordinator.load();
      if (status === 503) {
        assert.equal(retained?.refreshToken, session.refreshToken);
        assert.equal(account, session.userId);
      } else {
        assert.equal(retained, null);
        assert.equal(account, null);
      }
    } finally {
      gate.resolve();
      h.unmount();
    }
  });
}
