import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { runInNewContext } from "node:vm";
import * as React from "react";
import * as jsxRuntime from "react/jsx-runtime";
import * as query from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import ts from "typescript";
import { describe, expect, it, vi } from "vitest";

type NativeButton = { text: string; style?: string; onPress?: () => void };
type NativeProps = { children?: React.ReactNode; disabled?: boolean; onPress?: () => void };
const mobileRoot = resolve("../mobile/src");

/** Render current mobile source with native primitives shimmed into happy-dom.
 * The account screen, PrimaryButton, mobileApi and HTTP request helper are real.
 * Native Alert is captured at the OS boundary; no confirmation copy is mocked.
 */
function harness() {
  const alerts: { title: string; message: string; buttons: NativeButton[] }[] = [];
  const transport = vi.fn<typeof fetch>().mockResolvedValue(new Response(JSON.stringify({
    error: "validation_error", error_code: 1000, message: "Fixture denial after request capture",
  }), { status: 400, headers: { "Content-Type": "application/json" } }));
  const cache = new Map<string, Record<string, unknown>>();
  const deviceStorage = new Map<string, string>();
  const box = ({ children }: NativeProps) => <div>{children}</div>;
  const native = {
    Platform: { OS: "ios" },
    Alert: { alert: (title: string, message: string, buttons: NativeButton[]) => alerts.push({ title, message, buttons }) },
    AccessibilityInfo: { isReduceMotionEnabled: async () => false, addEventListener: () => ({ remove: () => undefined }) },
    AppState: { currentState: "active", addEventListener: () => ({ remove: () => undefined }) },
    Platform: { OS: "ios" },
    // Shared mobile controls animate (e.g. SegmentControl). Animations are
    // inert here: values hold numbers and start/stop do nothing.
    Animated: {
      Value: class {
        constructor(public value: number) {}
        setValue(value: number) { this.value = value; }
        interpolate() { return this; }
      },
      View: box,
      spring: () => ({ start: () => undefined, stop: () => undefined }),
      timing: () => ({ start: () => undefined, stop: () => undefined }),
    },
    Keyboard: { addListener: () => ({ remove: () => undefined }), dismiss: () => undefined },
    Platform: { OS: "android" },
    Share: { share: async () => ({}) },
    useWindowDimensions: () => ({ width: 390, height: 844, scale: 3, fontScale: 1 }),
    Image: () => null,
    Linking: { openSettings: vi.fn() },
    Pressable: ({ children, disabled, onPress, accessibilityLabel }: NativeProps & { accessibilityLabel?: string }) => <button aria-label={accessibilityLabel} disabled={disabled} onClick={onPress}>{typeof children === "function" ? children({ pressed: false }) : children}</button>,
    Modal: ({ visible, children }: NativeProps & { visible?: boolean }) => (visible ? <div role="dialog">{children}</div> : null),
    ScrollView: box,
    SafeAreaView: box,
    StyleSheet: { create: (styles: unknown) => styles },
    Switch: () => <input type="checkbox" readOnly />,
    Text: ({ children }: NativeProps) => <span>{children}</span>,
    View: box,
  };

  function load(path: string): Record<string, unknown> {
    const cached = cache.get(path);
    if (cached) return cached;
    const code = ts.transpileModule(readFileSync(path, "utf8"), {
      compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022, jsx: ts.JsxEmit.ReactJSX, esModuleInterop: true },
    }).outputText;
    const exported: Record<string, unknown> = {};
    cache.set(path, exported);
    runInNewContext(code, {
      exports: exported,
      process: { env: { EXPO_PUBLIC_API_BASE_URL: "https://mobile.example.test/api/v1" } },
      fetch: transport,
      __DEV__: false,
      setTimeout, clearTimeout, URL,
      requestAnimationFrame: (callback: (time: number) => void) => setTimeout(() => callback(Date.now()), 0),
      cancelAnimationFrame: (handle: ReturnType<typeof setTimeout>) => clearTimeout(handle),
      require: (name: string): unknown => {
        if (name === "react") return React;
        if (name === "react/jsx-runtime") return jsxRuntime;
        if (name === "@tanstack/react-query") return query;
        if (name === "react-native") return native;
        if (name === "@react-navigation/native") return { useFocusEffect: React.useEffect };
        if (name === "react-native-safe-area-context") return { SafeAreaView: box };
        if (name === "@react-native-async-storage/async-storage") return { __esModule: true, default: {
          getItem: async (key: string) => deviceStorage.get(key) ?? null,
          setItem: async (key: string, value: string) => { deviceStorage.set(key, value); },
          removeItem: async (key: string) => { deviceStorage.delete(key); },
        } };
        if (name === "react-native-svg") return { __esModule: true, default: box, Circle: () => null, Path: () => null };
        // Icon components are presentational; any named icon renders nothing.
        if (name === "expo/fetch") return { fetch: transport };
        if (name === "expo-web-browser") return { openBrowserAsync: vi.fn() };
        if (name === "lucide-react-native") return new Proxy({ __esModule: true }, { get: (target, key) => key in target ? target[key as keyof typeof target] : () => null });
        if (name === "expo-linear-gradient") return { LinearGradient: box };
        // Shared page containers animate the Duo rail inset; outside the
        // Duo they render a plain view, so a static stand-in suffices.
        // Floating header controls fall back to the theme surface without
        // liquid glass.
        if (name === "expo-glass-effect") return { GlassView: box, GlassContainer: box, isLiquidGlassAvailable: () => false };
        if (name === "react-native-reanimated") {
          const transition = { duration: () => transition, reduceMotion: () => transition };
          return {
            __esModule: true,
            default: { View: box },
            useAnimatedStyle: () => ({}),
            FadeIn: transition,
            FadeOut: transition,
            ReduceMotion: { System: "system" },
          };
        }
        if (name === "expo-constants") return { __esModule: true, default: { expoConfig: { version: "test" } } };
        // Native keyboard measurements are inert in this account deletion suite.
        if (name.endsWith("/KeyboardViewport")) return { KeyboardViewport: box };
        if (name.endsWith("/ThemeContext")) return { useTheme: () => ({ colors: load(resolve(mobileRoot, "theme/mobileTheme.ts")).darkColors, mode: "dark", preference: "dark", setPreference: vi.fn(), bubblePalette: "gray", setBubblePalette: vi.fn() }) };
        if (name.endsWith("/AuthSessionContext")) return { useAuthSession: () => ({ signOut: vi.fn() }) };
        if (name.endsWith("/useNetworkStatus")) return { useNetworkStatus: () => ({ isConnected: true, recheckConnection: vi.fn() }) };
        if (name.endsWith("/sessionStore")) return { loadStoredAuthSession: async () => ({ accessToken: "fixture-token" }), clearStoredAuthSession: vi.fn(), persistAuthSession: vi.fn(), authSessionGeneration: () => 0, commitRefreshedAuthSession: vi.fn() };
        if (name.endsWith("/telemetry")) return { capture: vi.fn() };
        // The Voice settings row is gated on a live feature read; this suite covers deletion only.
        if (name.endsWith("/assistantVoiceApi")) return { assistantVoiceFeatures: async () => [] };
        if (name.endsWith("/pushNotifications")) return { activatePushAfterLogin: vi.fn() };
        // No paired Apple Watch here, so the Apple Watch row stays hidden.
        if (name.endsWith("/watch/watchLink")) return { nativeWatchLink: () => null };
        if (name.endsWith("/errorMessages")) return { resolveErrorMessage: vi.fn() };
        if (name.endsWith("/OfflineBanner")) return { OfflineBanner: () => null };
        if (name.endsWith("/TelegramLinkModal")) return { TelegramLinkModal: () => null };
        if (name.endsWith("/ToastOverlay")) return { ToastOverlay: () => null };
        if (name === "./authDeviceApi") return {};
        if (name.startsWith(".")) {
          const target = resolve(dirname(path), name);
          if (name.endsWith(".json")) return JSON.parse(readFileSync(target, "utf8"));
          const source = [`${target}.ts`, `${target}.tsx`].find(existsSync);
          if (source) return load(source);
          throw new Error(`Missing mobile test module: ${target}`);
        }
        throw new Error(`Unexpected mobile test dependency: ${name}`);
      },
    }, { filename: path });
    return exported;
  }

  const AccountSettingsScreen = load(resolve(mobileRoot, "features/account/AccountSettingsScreen.tsx")).AccountSettingsScreen as React.ComponentType<{ navigation: { navigate: () => void } }>;
  const client = new query.QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity }, mutations: { retry: false } } });
  client.setQueryData(["account", "profile"], { id: "owner", display_name: "Owner", email: "owner@example.test" });
  client.setQueryData(["account", "notificationSettings"], { push_device_count: 1, push_enabled: true, telegram_connected: false });
  const MobileConsentProvider = load(resolve(mobileRoot, "lib/consent.tsx")).MobileConsentProvider as React.ComponentType<React.PropsWithChildren>;
  render(<query.QueryClientProvider client={client}><MobileConsentProvider><AccountSettingsScreen navigation={{ navigate: vi.fn() }} /></MobileConsentProvider></query.QueryClientProvider>);
  return { alerts, transport, client };
}

describe("actual mobile account deletion confirmation", () => {
  const open = async () => {
    await userEvent.click(screen.getByRole("button", { name: "Delete Account" }));
    return screen.getByRole("dialog");
  };

  it("discloses every managed Machine, paused workspace and retained record before confirmation", async () => {
    const { transport, client } = harness();
    const message = (await open()).textContent ?? "";
    expect(message).toMatch(/all (?:of your )?managed Machines/i);
    expect(message).toMatch(/paused \/workspace disks/i);
    expect(message).toMatch(/temporary (?:files|data)/i);
    expect(message).toMatch(/irreversible/i);
    expect(message).toMatch(/no snapshots/i);
    expect(message).toMatch(/no recovery or restore/i);
    expect(message).toMatch(/24 hours/i);
    expect(message).toMatch(/cleanup pending/i);
    expect(message).toMatch(/at most 1 hour/i);
    expect(message).toMatch(/30 days/i);
    expect(message).toMatch(/90 days/i);
    expect(message).toMatch(/audit and financial records/i);
    expect(transport).not.toHaveBeenCalled();
    client.clear();
  });

  it("keeps cancellation free of account deletion effects", async () => {
    const { transport, client } = harness();
    await open();
    await userEvent.click(screen.getByRole("button", { name: "Keep my account" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(transport).not.toHaveBeenCalled();
    await open();
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(transport).not.toHaveBeenCalled();
    client.clear();
  });

  it("sends the accepted policy through the real mobile HTTP helper only on explicit confirmation", async () => {
    const { transport, client } = harness();
    await open();
    expect(transport).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Delete Account permanently" }));
    await waitFor(() => expect(transport).toHaveBeenCalledWith("https://mobile.example.test/api/v1/users/me", expect.objectContaining({
      method: "DELETE",
      headers: expect.objectContaining({ "X-NyxID-Account-Deletion-Policy": "machine-data-provider-revocation-v2" }),
    })));
    client.clear();
  });
});
