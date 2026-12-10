import { appLocale, setAppTranslationLanguage, translateApp } from "../../i18n/appTranslation";
import { translate } from "../../i18n/translate";
import assert from "node:assert/strict";
import { URL, fileURLToPath } from "node:url";
import test from "node:test";
import { MfaChallengeError } from "../../lib/auth/mfaChallenge";
import { ApiError } from "../../lib/api/ApiError";
import { resolveErrorMessage } from "../../lib/api/errorMessages";
import { deferred, hookHarness } from "../assistant/assistantHookTestHarness";
import type { PublicAuthConfig } from "./publicAuthConfig";
import * as emailLogin from "./emailLogin";
import * as socialProviders from "../../lib/auth/socialProviders";
import * as publicAuthConfig from "./publicAuthConfig";
import * as socialCallback from "./socialCallback";
import { loadTestModule } from "../../lib/api/apiUrlTestHarness";

type Element = { type: unknown; props: Record<string, any> };
type LoginInput = ReturnType<typeof emailLogin.passwordLoginInput>;
type Session = {
  accessToken: string;
  refreshToken?: string;
  accessTokenExpiresAt: number;
};
const plain = <T>(value: T): T => JSON.parse(JSON.stringify(value));
const signedIn = {
  userId: "review-user",
  accessToken: "test-access-token",
  refreshToken: "test-refresh-token",
  expiresIn: 3600,
};

function elements(root: Element): Element[] {
  return [
    root,
    ...[root.props.children]
      .flat(Infinity)
      .flatMap((child) =>
        child && typeof child === "object" && "props" in child
          ? elements(child)
          : [],
      ),
  ];
}

function textContent(root: Element): string {
  return elements(root)
    .flatMap((element) => [element.props.children].flat(Infinity))
    .filter((child) => typeof child === "string")
    .join(" ");
}

function setup({
  state = "ready",
  providers = [],
  emailEnabled = true,
  getFrontendUrl = () => "https://nyxid.example",
  beforeMount = () => {},
  platform = "ios",
  opening,
}: {
  state?: "ready" | "loading" | "error";
  providers?: PublicAuthConfig["socialProviders"];
  emailEnabled?: boolean;
  getFrontendUrl?: () => string;
  beforeMount?: () => void;
  platform?: "ios" | "android";
  opening?: Promise<{ type: string }>;
} = {}) {
  const config: PublicAuthConfig = {
    emailAuthEnabled: emailEnabled,
    socialProviders: providers,
  };
  let keyboardVisible = false;
  const announcements: string[] = [];
  const calls: LoginInput[] = [];
  const sessions: Session[] = [];
  const socialUrls: string[] = [];
  let openSocial: () => Promise<{ type: "success"; url: string } | { type: "cancel" }> =
    async () => ({ type: "cancel" });
  const registrationUrls: string[] = [];
  const navigations: string[] = [];
  const waitlistUrls: string[] = [];
  const urlListeners: Array<(event: { url: string }) => void> = [];
  let login = async (_input: LoginInput) => signedIn;
  let refetch = async () => ({ data: config, error: null as Error | null });
  let configState = state;
  let currentConfig = config;
  let configRefetches = 0;
  const appStateListeners: Array<(state: string) => void> = [];
  const focusListeners = new Map<string, Set<() => void>>();
  const colors = new Proxy(
    { danger: "#f00", dangerTone: { bg: "#fee", border: "#f00" } },
    { get: (target, key) => Reflect.get(target, key) ?? "#111" },
  );
  const jsx = (type: unknown, props: Record<string, unknown>) => ({
    type,
    props,
  });
  const harness = hookHarness<Element>({
    "./ResendVerificationEmail": { ResendVerificationEmail: "ResendVerificationEmail" },
    "react/jsx-runtime": { jsx, jsxs: jsx, Fragment: "Fragment" },
    "../../i18n/LanguageProvider": { useAppLanguage: () => ({ language: appLocale(), t: translateApp }) },
    "expo-crypto": {
      getRandomBytesAsync: async (length: number) => new Uint8Array(length),
      digestStringAsync: async () => "fixture-challenge",
      CryptoDigestAlgorithm: { SHA256: "SHA-256" },
      CryptoEncoding: { BASE64: "base64" },
    },
    "expo-web-browser": {
      openBrowserAsync: async (url: string) => {
        registrationUrls.push(url);
        return opening ?? { type: platform === "android" ? "opened" : "dismiss" };
      },
      openAuthSessionAsync: async (url: string) => {
        socialUrls.push(url);
        return openSocial();
      },
    },
    "@react-navigation/native": { useIsFocused: () => true },
    "@tanstack/react-query": {
      useQuery: () => ({
        data: configState === "loading" ? undefined : currentConfig,
        isPending: configState === "loading",
        isError: configState === "error",
        isFetching: configState === "loading",
        refetch: async () => {
          configRefetches++;
          const result = await refetch();
          configState = result.error ? "error" : "ready";
          currentConfig = result.data;
          harness.render();
          return result;
        },
      }),
    },
    "react-native": {
      ...Object.fromEntries(
        [
          "ActivityIndicator",
          "Pressable",
          "ScrollView",
          "Text",
          "TextInput",
          "View",
          "KeyboardAvoidingView",
        ].map((name) => [name, name]),
      ),
      Platform: { OS: platform },
      AccessibilityInfo: {announceForAccessibility: (message: string) => announcements.push(message)},
      Keyboard: { metrics: () => keyboardVisible ? { screenY: 500 } : undefined },
      StyleSheet: { create: (styles: unknown) => styles },
      AppState: {
        currentState: "active",
        addEventListener: (
          event: string,
          listener: (state: string) => void,
        ) => {
          if (event === "blur" || event === "focus") {
            const callbacks = focusListeners.get(event) ?? new Set();
            callbacks.add(listener as () => void);
            focusListeners.set(event, callbacks);
            return { remove: () => callbacks.delete(listener as () => void) };
          }
          if (event === "change") appStateListeners.push(listener);
          return { remove: () => {} };
        },
      },
      Linking: {
        openURL: async (url: string) => {
          waitlistUrls.push(url);
        },
        getInitialURL: async () => null,
        addEventListener: (
          _event: string,
          listener: (event: { url: string }) => void,
        ) => {
          urlListeners.push(listener);
          return {
            remove: () => {
              urlListeners.splice(urlListeners.indexOf(listener), 1);
            },
          };
        },
      },
    },
    "react-native-svg": {
      default: "Svg",
      Path: "Path",
      Defs: "Defs",
      LinearGradient: "LinearGradient",
      Stop: "Stop",
    },
    "expo-linear-gradient": { LinearGradient: "ExpoLinearGradient" },
    "../../components/ScreenContainer": { ScreenContainer: "ScreenContainer" },
    "../../components/ToastOverlay": { ToastOverlay: "ToastOverlay" },
    "../../lib/auth/sessionStore": { authSessionGeneration: () => 0 },
    "../../lib/api/mobileApi": {
      mobileApi: {
        loginWithPassword: (input: LoginInput) => {
          calls.push(plain(input));
          return login(input);
        },
        verifyMfa: (body: { code: string; mfa_token: string }) => {
          calls.push({ mfaCode: body.code } as LoginInput);
          return Promise.resolve(signedIn);
        },
        getSocialAuthorizeUrl: (provider: string) =>
          `https://example.test/${provider}`,
      },
    },
    "../../lib/api/errorMessages": {
      resolveErrorMessage,
    },
    "./AuthSessionContext": {
      useAuthSession: () => ({
        signInWithSession: async (session: Session) => {
          sessions.push(plain(session));
        },
      }),
    },
    "./emailLogin": emailLogin,
    "../../lib/api/publicAuthApi": { getPublicAuthConfig: async () => config },
    "./publicAuthConfig": publicAuthConfig,
    "./socialCallback": socialCallback,
    "../../lib/auth/socialProviders": socialProviders,
    "../../lib/telemetry": { capture: () => {} },
    "../../lib/env": { getFrontendUrl, NYXID_APP_SCHEME: "nyxid" },
    "./useAuthTheme": { useAuthTheme: () => ({ colors }) },
    "./AuthTextInput": { AuthTextInput: "TextInput" },
    "./AuthSubmitButton": { AuthSubmitButton: "AuthSubmitButton" },
    "../../theme/flowStyles": { createFlowStyles: () => ({}) },
    "../../components/brand/BrandNebula": {
      BrandNebula: "BrandNebula",
      BreathingMark: "BreathingMark",
      RiseIn: "RiseIn",
    },
    "lucide-react-native": {
      Eye: "Eye",
      EyeOff: "EyeOff",
      LockKeyhole: "LockKeyhole",
      Mail: "Mail",
    },
    "../../components/brand/PortalMark": { PortalMarkLogo: "PortalMarkLogo" },
    "../../components/workspace/KeyboardScrollView": {
      KeyboardScrollView: "KeyboardScrollView",
    },
  });
  harness.mock("../account/useAccountWebsite", harness.load(
    fileURLToPath(new URL("../account/useAccountWebsite.ts", import.meta.url)),
  ));
  const { AuthHomeScreen } = harness.load(
    fileURLToPath(new URL("./AuthHomeScreen.tsx", import.meta.url)),
  ) as { AuthHomeScreen: (props: unknown) => Element };
  beforeMount();
  harness.mount(() =>
    AuthHomeScreen({
      navigation: { navigate: (route: string) => navigations.push(route) },
    }),
  );

  function input(label: string) {
    const element = elements(harness.value()).find(
      (element) =>
        element.type === "TextInput" &&
        element.props.accessibilityLabel === label,
    );
    assert.ok(element, `Expected visible ${label} input`);
    return element;
  }
  function submit() {
    const element = elements(harness.value()).find(
      (element) => element.type === "AuthSubmitButton",
    );
    assert.ok(element, "Expected email sign-in action");
    return element;
  }
  const social = () =>
    elements(harness.value()).filter(
      (element) => typeof element.props.provider === "string",
    );
  function change(label: string, value: string) {
    input(label).props.onChangeText(value);
    harness.flush();
  }
  return {
    harness,
    input,
    submit,
    social,
    change,
    calls,
    announcements,
    showKeyboard: () => { keyboardVisible = true; },
    sessions,
    socialUrls,
    setOpenSocial: (handler: typeof openSocial) => { openSocial = handler; },
    registrationUrls,
    emitFocus: (event: string) => {
      for (const listener of focusListeners.get(event) ?? []) listener();
    },
    waitlistUrls,
    navigations,
    configRefetches: () => configRefetches,
    setLogin: (handler: typeof login) => {
      login = handler;
    },
    setRefetch: (handler: typeof refetch) => {
      refetch = handler;
    },
    setEmailEnabled: (enabled: boolean) => {
      config.emailAuthEnabled = enabled;
      harness.render();
    },
    openUrl: (url: string) => {
      for (const listener of [...urlListeners]) listener({ url });
      harness.flush();
    },
    background: () => {
      for (const listener of appStateListeners) listener("background");
      harness.flush();
    },
    foreground: () => {
      for (const listener of appStateListeners) listener("active");
      harness.flush();
    },
  };
}

for (const platform of ["ios", "android"] as const) {
  test(`email form keeps its actions scrollable with native keyboard handling (${platform})`, async (t) => {
    const screen = setup({
      platform,
      providers: ["google", "github", "apple"],
    });
    t.after(screen.harness.unmount);
    const scroller = elements(screen.harness.value()).find(
      (element) => element.type === "KeyboardScrollView",
    );
    assert.ok(scroller);
    assert.equal(
      scroller.props.keyboardDismissMode,
      platform === "ios" ? "interactive" : "none",
      "dragging the Android form must keep the IME open",
    );
    assert.equal(scroller.props.keyboardShouldPersistTaps, "handled");
    assert.ok(
      elements(scroller).includes(screen.submit()),
      "submit remains inside the keyboard-aware scroll content",
    );
    assert.equal(
      elements(screen.harness.value()).some(
        (element) => element.type === "KeyboardAvoidingView",
      ),
      false,
      "keyboard space is reserved only once",
    );

    screen.setLogin(async () => {
      throw new Error("Invalid email or password");
    });
    screen.change("Email", "reviewer@example.test");
    screen.change("Password", "wrong-password");
    screen.submit().props.onPress();
    await screen.harness.settle();
    const nextScroller = elements(screen.harness.value()).find(
      (element) => element.type === "KeyboardScrollView",
    );
    assert.ok(nextScroller);
    assert.match(textContent(nextScroller), /Invalid email or password/);
    assert.ok(elements(nextScroller).includes(screen.submit()));
  });
}

for (const emailEnabled of [false, true]) {
  test(`email login adopts the session when registration is ${emailEnabled ? "enabled" : "disabled"}`, async (t) => {
    const screen = setup({ emailEnabled });
    t.after(screen.harness.unmount);
    screen.change("Email", "recovery@example.test");
    const resend = elements(screen.harness.value()).find((node) => node.type === "ResendVerificationEmail");
    assert.equal(resend?.props.email, "recovery@example.test", "existing accounts can recover even when signup is disabled");
    assert.equal(screen.input("Password").props.secureTextEntry, true);
    assert.equal(screen.social().length, 0);
    assert.equal(screen.submit().props.disabled, true);
    screen.change("Email", " reviewer@example.test ");
    screen.change("Password", " review password ");
    assert.equal(screen.submit().props.disabled, false);
    const started = Date.now();
    screen.submit().props.onPress();
    await screen.harness.settle();
    assert.deepEqual(screen.calls, [
      {
        email: "reviewer@example.test",
        password: " review password ",
      },
    ]);
    assert.equal(screen.sessions.length, 1);
    assert.deepEqual(
      {
        accessToken: screen.sessions[0]!.accessToken,
        refreshToken: screen.sessions[0]!.refreshToken,
      },
      {
        accessToken: signedIn.accessToken,
        refreshToken: signedIn.refreshToken,
      },
    );
    assert.ok(screen.sessions[0]!.accessTokenExpiresAt >= started + 3_600_000);
    assert.ok(
      screen.sessions[0]!.accessTokenExpiresAt <= Date.now() + 3_600_000,
    );
    assert.equal(
      screen.configRefetches(),
      0,
      "Email does not start another config request",
    );
  });
}

for (const emailEnabled of [false, true]) {
  for (let subset = 0; subset < 8; subset++) {
    const order = ["google", "github", "apple"] as const;
    const providers = order.filter((_, i) => (subset & (1 << i)) !== 0);
    test(`sign-in renders provider subset ${subset} with email ${emailEnabled ? "on" : "off"}`, (t) => {
      const screen = setup({
        emailEnabled,
        providers: [...providers].reverse(),
      });
      t.after(screen.harness.unmount);
      assert.deepEqual(
        screen.social().map((element) => element.props.provider),
        providers,
      );
      assert.deepEqual(
        screen.social().map((element) => element.props.label),
        providers.map(
          (provider) =>
            `Continue with ${{ google: "Google", github: "GitHub", apple: "Apple" }[provider]}`,
        ),
      );
      const tree = elements(screen.harness.value());
      for (const label of ["Email", "Password"]) {
        assert.equal(
          tree.some((element) => element.props.accessibilityLabel === label),
          true,
        );
      }
      assert.equal(
        tree.some(
          (element) =>
            element.type === "AuthSubmitButton" &&
            element.props.label === "Sign In",
        ),
        true,
      );
      assert.equal(
        tree.some(
          (element) =>
            element.type === "Text" &&
            textContent(element) === "or continue with email",
        ),
        providers.length > 0,
      );
      assert.equal(
        tree.some(
          (element) => element.props.accessibilityLabel === "Create account",
        ),
        emailEnabled,
      );
      if (providers.length > 0) {
        assert.ok(
          tree.indexOf(screen.social().at(-1)!) <
            tree.indexOf(screen.input("Email")),
          "provider rows precede email, matching the web",
        );
      }
    });
  }
}

for (const state of ["loading", "error"] as const) {
  test(`unavailable ${state} config keeps email login and provider retry without offering undiscovered providers`, async (t) => {
    const screen = setup({
      state,
      providers: ["google", "github", "apple"],
      emailEnabled: true,
    });
    t.after(screen.harness.unmount);
    assert.deepEqual(screen.social(), []);
    screen.input("Email");
    screen.input("Password");
    assert.equal(
      elements(screen.harness.value()).some(
        (element) => element.props.accessibilityLabel === "Create account",
      ),
      false,
    );
    if (state === "error") {
      const retry = elements(screen.harness.value()).find(
        (element) =>
          element.type === "Pressable" &&
          textContent(element) === "Retry sign-in options",
      );
      assert.ok(retry);
      retry.props.onPress();
      await screen.harness.settle();
      assert.equal(screen.configRefetches(), 1);
      assert.doesNotMatch(
        textContent(screen.harness.value()),
        /still sign in with email/,
      );
    } else {
      assert.match(
        textContent(screen.harness.value()),
        /Loading sign-in options/,
      );
    }
  });
}

test("disabling registration keeps email credentials and social providers while hiding Create account", (t) => {
  const screen = setup({ providers: ["google", "github", "apple"] });
  t.after(screen.harness.unmount);
  screen.change("Email", "reviewer@example.test");
  screen.change("Password", "password");
  screen.setEmailEnabled(false);
  assert.equal(screen.input("Email").props.value, "reviewer@example.test");
  assert.equal(screen.input("Password").props.value, "password");
  assert.equal(screen.submit().props.disabled, false);
  assert.deepEqual(
    screen.social().map((element) => element.props.provider),
    ["google", "github", "apple"],
  );
  assert.equal(
    elements(screen.harness.value()).some(
      (element) => element.props.accessibilityLabel === "Create account",
    ),
    false,
  );
});

test("Create account opens the configured registration page only when registration is enabled", async (t) => {
  const screen = setup({ emailEnabled: false });
  t.after(screen.harness.unmount);
  assert.deepEqual(screen.registrationUrls, []);
  screen.setEmailEnabled(true);
  const registration = elements(screen.harness.value()).find(
    (element) => element.props.accessibilityLabel === "Create account",
  );
  assert.ok(registration);
  assert.equal(registration.props.accessibilityRole, "link");
  assert.equal(registration.props.style.minHeight, 44);
  registration.props.onPress();
  await screen.harness.settle();
  assert.deepEqual(screen.registrationUrls, ["https://nyxid.example/register?from=mobile"]);
  assert.equal(
    screen.sessions.length,
    0,
    "closing registration cannot authenticate an account",
  );
  assert.match(
    textContent(screen.harness.value()),
    /Back from the NyxID website/,
  );
  assert.deepEqual(screen.calls, []);
  screen.setEmailEnabled(false);
  registration.props.onPress();
  await screen.harness.settle();
  assert.equal(
    screen.registrationUrls.length,
    1,
    "a stale registration action cannot bypass the config gate",
  );
});

test("Android registration waits for the user to return and leaves sign-in to the app", async (t) => {
  const screen = setup({ platform: "android" });
  t.after(screen.harness.unmount);
  const registration = elements(screen.harness.value()).find(
    (element) => element.props.accessibilityLabel === "Create account",
  );
  assert.ok(registration);
  registration.props.onPress();
  await screen.harness.settle();
  assert.deepEqual(screen.registrationUrls, ["https://nyxid.example/register?from=mobile"]);
  screen.foreground();
  await screen.harness.settle();
  assert.match(textContent(screen.harness.value()), /Complete registration on the NyxID website/);
  screen.background();
  screen.foreground();
  await screen.harness.settle();
  assert.match(textContent(screen.harness.value()), /Back from the NyxID website/);
  assert.deepEqual(screen.sessions, []);
  assert.deepEqual(screen.calls, []);
});

test("the registration return link shows sign-in guidance without creating a session", async (t) => {
  const screen = setup();
  t.after(screen.harness.unmount);
  screen.openUrl("nyxid://auth/registration-return?token=fixture");
  assert.doesNotMatch(textContent(screen.harness.value()), /Sign in with the email and password you registered/);

  screen.openUrl("nyxid://auth/registration-return");
  assert.match(textContent(screen.harness.value()), /Sign in with the email and password you registered/);
  assert.deepEqual(screen.sessions, []);
  assert.deepEqual(screen.calls, []);
});

test("registration-disabled social sign-in still verifies MFA, supports recovery and keeps legal links", async (t) => {
  const screen = setup({ emailEnabled: false, providers: ["google"] });
  t.after(screen.harness.unmount);
  const callback = "nyxid://auth/social/callback#status=mfa_required&provider=google&mfa_token=synthetic-challenge";
  screen.openUrl(callback);
  assert.doesNotMatch(textContent(screen.harness.value()), /Verify your Google sign-in/);
  screen.setOpenSocial(async () => ({ type: "success", url: callback }));
  screen.social()[0]!.props.onPress();
  await screen.harness.settle();
  assert.match(
    textContent(screen.harness.value()),
    /Verify your Google sign-in/,
  );
  assert.equal(
    elements(screen.harness.value()).some(
      (element) =>
        element.props.accessibilityLabel === "Email" ||
        element.props.accessibilityLabel === "Password",
    ),
    false,
  );
  const recovery = elements(screen.harness.value()).find(
    (element) =>
      element.type === "Pressable" &&
      textContent(element) === "Use a recovery code",
  );
  assert.ok(recovery);
  recovery.props.onPress();
  screen.harness.flush();
  screen.change("Recovery code", "abcdef12");
  assert.equal(screen.submit().props.disabled, false);
  screen.submit().props.onPress();
  await screen.harness.settle();
  assert.deepEqual(screen.calls, [{ mfaCode: "abcdef12" }]);
  assert.equal(screen.sessions.length, 1);
  assert.equal(screen.input("Password").props.value, "");
  assert.equal(
    elements(screen.harness.value()).some(
      (element) => element.props.accessibilityLabel === "Recovery code",
    ),
    false,
  );
  for (const label of ["Terms", "Privacy"]) {
    const link = elements(screen.harness.value()).find(
      (element) => element.type === "Text" && textContent(element) === label,
    );
    assert.ok(link);
    link.props.onPress();
  }
  assert.deepEqual(screen.navigations, ["TermsOfService", "PrivacyPolicy"]);
});

test("registration-disabled configuration preserves provider error mapping and email login", async (t) => {
  const screen = setup({ emailEnabled: false, providers: ["github"] });
  t.after(screen.harness.unmount);
  screen.setOpenSocial(async () => ({
    type: "success",
    url: "nyxid://auth/social/callback?status=error&provider=github&error=social_auth_conflict",
  }));
  screen.social()[0]!.props.onPress();
  await screen.harness.settle();
  assert.match(
    textContent(screen.harness.value()),
    /This email is linked to another login method\./,
  );
  assert.equal(screen.sessions.length, 0);
  screen.input("Email");
  screen.input("Password");
});

test("registration-disabled email authentication handles the actual MFA challenge before adopting a session", async (t) => {
  const screen = setup({ emailEnabled: false });
  t.after(screen.harness.unmount);
  screen.setLogin(async () => {
    throw new MfaChallengeError("synthetic-challenge");
  });
  screen.change("Email", "reviewer@example.test");
  screen.change("Password", "password");
  screen.submit().props.onPress();
  await screen.harness.settle();
  assert.equal(screen.sessions.length, 0);
  assert.equal(screen.input("Authenticator code").props.value, "");
  assert.equal(screen.submit().props.disabled, true);
  screen.change("Authenticator code", "12");
  assert.equal(screen.submit().props.disabled, true);
  screen.change("Authenticator code", "012345");
  assert.equal(screen.submit().props.disabled, false);
  screen.submit().props.onPress();
  await screen.harness.settle();
  assert.deepEqual(screen.calls, [
    { email: "reviewer@example.test", password: "password" },
    { mfaCode: "012345" },
  ]);
  assert.equal(screen.sessions.length, 1);
});

for (const validationError of [false, true]) test(`${validationError ? "invalid email" : "failed credentials"} marks only the password field and permits retry without a false MFA prompt`, async (t) => {
  const screen = setup({ emailEnabled: false });
  t.after(screen.harness.unmount);
  screen.setLogin(async () => {
    throw new ApiError({
      errorKey: validationError ? "validation_error" : "authentication_failed",
      errorCode: validationError ? 1008 : 2000,
      statusCode: validationError ? 400 : 401,
      message: validationError ? "Validation error: email: Invalid email address" : "Invalid email or password",
    });
  });
  screen.change("Email", "reviewer@example.test");
  screen.change("Password", "wrong-password");
  screen.submit().props.onPress();
  await screen.harness.settle();
  assert.match(
    textContent(screen.harness.value()),
    /Incorrect login details\./,
  );
  assert.equal(screen.input("Email").props.invalid, undefined);
  assert.equal(screen.input("Email").props.frameStyle.borderColor, "#111");
  assert.equal(screen.input("Password").props.invalid, true);
  assert.equal(Object.assign({}, ...screen.input("Password").props.frameStyle).borderColor, "#f00");
  const alert = elements(screen.harness.value()).find(
    (element) => element.props.accessibilityRole === "alert",
  )!;
  assert.equal(textContent(alert), "Incorrect login details.");
  assert.equal(alert.props.style.borderWidth, undefined);
  assert.equal(alert.props.style.backgroundColor, undefined);
  const alertText = elements(alert).find((element) => element.type === "Text")!;
  assert.equal(
    alertText.props.numberOfLines,
    undefined,
    "credential errors can wrap on narrow screens and at larger text sizes",
  );
  assert.equal(screen.sessions.length, 0);
  assert.equal(
    elements(screen.harness.value()).some(
      (element) => element.props.accessibilityLabel === "Authenticator code",
    ),
    false,
  );
  screen.setLogin(async () => signedIn);
  screen.change("Password", "correct-password");
  assert.equal(screen.input("Password").props.invalid, false);
  assert.doesNotMatch(textContent(screen.harness.value()), /Incorrect login details\./);
  screen.submit().props.onPress();
  await screen.harness.settle();
  assert.equal(screen.calls.length, 2);
  assert.equal(screen.sessions.length, 1);
});

test("registration-disabled email login preserves the server's inactive-account error", async (t) => {
  const screen = setup({
    emailEnabled: false,
    providers: ["google", "github", "apple"],
  });
  t.after(screen.harness.unmount);
  screen.setLogin(async () => {
    throw new ApiError({
      errorKey: "forbidden",
      errorCode: 1002,
      statusCode: 403,
      message: "Account is deactivated",
    });
  });
  screen.change("Email", "inactive@example.test");
  screen.change("Password", "password");
  screen.submit().props.onPress();
  await screen.harness.settle();
  assert.match(textContent(screen.harness.value()), /Account is deactivated/);
  assert.equal(screen.sessions.length, 0);
  assert.equal(screen.submit().props.disabled, false);
  assert.equal(
    elements(screen.harness.value()).some(
      (element) => element.props.accessibilityLabel === "Authenticator code",
    ),
    false,
  );
  assert.deepEqual(
    screen.social().map((element) => element.props.provider),
    ["google", "github", "apple"],
  );
});

test("a pending email attempt blocks duplicate presses and concurrent social login", async (t) => {
  const screen = setup({ providers: ["google"] });
  t.after(screen.harness.unmount);
  const pending = deferred<typeof signedIn>();
  screen.setLogin(() => pending.promise);
  screen.change("Email", "reviewer@example.test");
  screen.change("Password", "password");
  const staleSubmit = screen.submit().props.onPress;
  const staleSocial = screen.social()[0]!.props.onPress;
  staleSubmit();
  staleSubmit();
  staleSocial();
  screen.harness.flush();
  assert.equal(screen.calls.length, 1);
  assert.equal(screen.submit().props.disabled, true);
  assert.equal(screen.input("Email").props.editable, false);
  assert.equal(screen.social()[0]!.props.disabled, true);
  assert.equal(screen.configRefetches(), 0);
  assert.deepEqual(screen.socialUrls, []);
  pending.resolve(signedIn);
  await screen.harness.settle();
  assert.equal(screen.sessions.length, 1);
});

test("social login remains configured and revalidates availability before opening OAuth", async (t) => {
  const screen = setup({ providers: ["github"] });
  t.after(screen.harness.unmount);
  assert.deepEqual(
    screen.social().map((element) => element.props.provider),
    ["github"],
  );
  screen.setRefetch(async () => ({
    data: { emailAuthEnabled: false, socialProviders: [] },
    error: null,
  }));
  screen.social()[0]!.props.onPress();
  await screen.harness.settle();
  assert.equal(screen.configRefetches(), 1);
  assert.deepEqual(screen.socialUrls, []);
  assert.match(
    textContent(screen.harness.value()),
    /GitHub sign-in is not enabled/,
  );
  assert.equal(screen.input("Password").props.editable, true);
});

test("a timed-out provider check recovers through config retry without a stale login error", async (t) => {
  const screen = setup({ providers: ["google"] });
  t.after(screen.harness.unmount);
  const config = {
    emailAuthEnabled: false,
    socialProviders: ["google"] as const,
  };
  screen.setRefetch(async () => ({
    data: { ...config, socialProviders: [...config.socialProviders] },
    error: new Error(
      "Loading sign-in options timed out. Check your connection and try again.",
    ),
  }));
  screen.social()[0]!.props.onPress();
  await screen.harness.settle();
  assert.deepEqual(
    screen.socialUrls,
    [],
    "failed provider discovery must not open OAuth",
  );
  assert.deepEqual(screen.social(), []);
  const retry = elements(screen.harness.value()).find(
    (element) =>
      element.type === "Pressable" &&
      textContent(element) === "Retry sign-in options",
  );
  assert.ok(retry);
  assert.match(
    textContent(screen.harness.value()),
    /Could not load sign-in options/,
  );
  assert.doesNotMatch(
    textContent(screen.harness.value()),
    /Loading sign-in options timed out/,
  );

  screen.setRefetch(async () => ({
    data: { ...config, socialProviders: [...config.socialProviders] },
    error: null,
  }));
  retry.props.onPress();
  await screen.harness.settle();
  assert.deepEqual(
    screen.social().map((element) => element.props.provider),
    ["google"],
  );
  assert.doesNotMatch(
    textContent(screen.harness.value()),
    /timed out|Could not load sign-in options/,
  );
  assert.equal(screen.configRefetches(), 2);
  assert.equal(screen.social()[0]!.props.disabled, false);
  assert.deepEqual(screen.sessions, []);

  screen.social()[0]!.props.onPress();
  await screen.harness.settle();
  assert.equal(
    screen.configRefetches(),
    3,
    "retrying Google still revalidates the provider",
  );
  assert.equal(screen.socialUrls.length, 1);
  assert.match(
    textContent(screen.harness.value()),
    /Sign-in was closed \(cancel\)/,
  );
});

test("a pending social attempt blocks concurrent email login", async (t) => {
  const screen = setup({ providers: ["apple"] });
  t.after(screen.harness.unmount);
  const pending = deferred<{ data: PublicAuthConfig; error: Error | null }>();
  screen.setRefetch(() => pending.promise);
  screen.change("Email", "reviewer@example.test");
  screen.change("Password", "password");
  const staleSubmit = screen.submit().props.onPress;
  screen.social()[0]!.props.onPress();
  staleSubmit();
  screen.harness.flush();
  assert.equal(screen.submit().props.disabled, true);
  assert.equal(screen.input("Password").props.editable, false);
  assert.deepEqual(screen.calls, []);
  pending.resolve({
    data: { emailAuthEnabled: false, socialProviders: ["apple"] },
    error: null,
  });
  await screen.harness.settle();
  assert.equal(screen.socialUrls.length, 1);
  assert.equal(screen.submit().props.disabled, false);
});

test("backgrounding clears password and authenticator data", (t) => {
  const screen = setup();
  t.after(screen.harness.unmount);
  screen.change("Email", "reviewer@example.test");
  screen.change("Password", "password");
  screen.background();
  assert.equal(screen.input("Password").props.value, "");
  assert.equal(screen.input("Email").props.value, "reviewer@example.test");
  assert.equal(screen.submit().props.disabled, true);
});

test("registration and waitlist callbacks resolve the domain after import and at each press", async (t) => {
  const domains = loadTestModule<typeof import("../../lib/domains")>(
    "../domains.ts",
    {
      process: {
        env: {
          EXPO_PUBLIC_API_BASE_URL: "https://old-api.example/api/v1",
          EXPO_PUBLIC_FRONTEND_URL: "https://old.example",
          EXPO_PUBLIC_LEGAL_BASE_URL: "https://old.example",
          EXPO_PUBLIC_NEW_API_BASE_URL: "https://api.nyxid.ai/api/v1",
          EXPO_PUBLIC_NEW_FRONTEND_URL: "https://nyxid.ai",
          EXPO_PUBLIC_NEW_LEGAL_BASE_URL: "https://nyxid.ai",
        },
      },
    },
  );
  const screen = setup({
    providers: ["google"],
    getFrontendUrl: domains.getFrontendUrl,
    beforeMount: () => domains.selectNewDomains(true),
  });
  t.after(screen.harness.unmount);
  const registration = elements(screen.harness.value()).find(
    (element) => element.props.accessibilityLabel === "Create account",
  )!;
  registration.props.onPress();
  await screen.harness.settle();
  assert.deepEqual(screen.registrationUrls, ["https://nyxid.ai/register?from=mobile"]);
  screen.setOpenSocial(async () => ({
    type: "success",
    url: "nyxid://auth/social/callback?status=error&error=social_auth_registration_closed",
  }));
  screen.social()[0]!.props.onPress();
  await screen.harness.settle();
  const waitlist = elements(screen.harness.value()).find(
    (element) =>
      element.type === "Text" && textContent(element) === "Join the waitlist",
  );
  assert.ok(waitlist);
  waitlist.props.onPress();
  assert.deepEqual(screen.waitlistUrls, ["https://nyxid.ai"]);
  // Existing event handlers must not retain a URL from their earlier render.
  domains.selectNewDomains(false);
  registration.props.onPress();
  waitlist.props.onPress();
  await screen.harness.settle();
  assert.deepEqual(screen.registrationUrls, [
    "https://nyxid.ai/register?from=mobile",
    "https://old.example/register?from=mobile",
  ]);
  assert.deepEqual(screen.waitlistUrls, [
    "https://nyxid.ai",
    "https://old.example",
  ]);
});

test("sign-in delegates idle, ready, pending and MFA submits to the shared primary button", async (t) => {
  const screen = setup();
  t.after(screen.harness.unmount);
  assert.equal(screen.submit().props.disabled, true);
  assert.equal(screen.submit().props.loading, false);
  screen.change("Email", "reviewer@example.test");
  screen.change("Password", "password");
  assert.equal(screen.submit().props.disabled, false);
  let rejectLogin!: (reason: unknown) => void;
  screen.setLogin(
    () =>
      new Promise((_resolve, reject) => {
        rejectLogin = reject;
      }),
  );
  screen.submit().props.onPress();
  screen.harness.flush();
  assert.equal(screen.submit().props.loading, true);
  assert.equal(screen.submit().props.disabled, true);
  assert.equal(screen.submit().props.label, "Signing in...");
  rejectLogin(new MfaChallengeError("synthetic-challenge"));
  await screen.harness.settle();
  assert.equal(screen.submit().props.loading, false);
  assert.equal(screen.submit().props.label, "Verify & sign in");
  screen.change("Authenticator code", "12");
  assert.equal(screen.submit().props.disabled, true);
  screen.change("Authenticator code", "012345");
  assert.equal(screen.submit().props.disabled, false);
});

for (const platform of ["ios", "android"] as const) test(`P11 wrong password is inline, announced and reachable with keyboard open (${platform})`, async (t) => {
  const screen = setup({platform}); t.after(screen.harness.unmount);
  const scroller=elements(screen.harness.value()).find(e=>e.type==="KeyboardScrollView")!;
  const scrolls: unknown[]=[];
  scroller.props.revealController.current={reveal:(view:unknown)=>scrolls.push(view)};
  screen.showKeyboard(); screen.change("Email","reviewer@example.test"); screen.change("Password","wrong");
  screen.setLogin(async()=>{throw new ApiError({statusCode:401,errorCode:2000,errorKey:"authentication_failed",message:"Invalid email or password"});});
  screen.submit().props.onPress(); await screen.harness.settle();
  const all=elements(screen.harness.value()); const alert=all.find(e=>e.props.accessibilityRole==="alert" && textContent(e).includes("Incorrect login details."));
  assert.ok(alert,"login failure must be an accessible alert"); assert.equal(alert.props.accessibilityLiveRegion,"assertive");
  assert.ok(all.indexOf(alert)<all.indexOf(screen.submit()),"error sits immediately above the sign-in action");
  assert.ok(all.indexOf(alert)>all.indexOf(screen.input("Password")));
  alert.props.ref.current={measureInWindow:(cb:any)=>cb(20,650,350,48)};
  alert.props.onLayout();
  assert.deepEqual(scrolls,[alert.props.ref.current],"banner delegates to the shared measured keyboard viewport");
  assert.deepEqual(screen.announcements,platform==="ios"?["Incorrect login details."]:[]);
  screen.harness.render(); assert.match(textContent(screen.harness.value()),/Incorrect login details\./);
  screen.change("Password","changed"); assert.doesNotMatch(textContent(screen.harness.value()),/Incorrect login details\./);
});


test("P1-6 retained login error follows language changes without resubmitting or changing input", async (t) => {
  const screen = setup(); t.after(() => {screen.harness.unmount();setAppTranslationLanguage('en');});
  screen.change("Email", "reviewer@example.test");screen.change("Password", "wrong");
  screen.setLogin(async()=>{throw new ApiError({statusCode:401,errorCode:2000,errorKey:'authentication_failed',message:'Authentication failed: Invalid email or password'});});
  screen.submit().props.onPress();await screen.harness.settle();
  for (const language of ['zh-CN','zh-TW','en'] as const) {
    setAppTranslationLanguage(language);screen.harness.render();
    const alert=elements(screen.harness.value()).find(e=>e.props.accessibilityRole==='alert');
    assert.ok(alert);assert.equal(textContent(alert).trim(),translate(language,'Incorrect login details.'));
    assert.equal(screen.input(translate(language,'Password')).props.invalid,true);
    assert.equal(screen.calls.length,1);assert.equal(screen.input(translate(language,'Email')).props.value,'reviewer@example.test');
  }
});


test("a fast Android registration return has an explicit in-screen way out", async (t) => {
  const opening = deferred<{ type: string }>();
  const screen = setup({ platform: "android", opening: opening.promise });
  t.after(screen.harness.unmount);
  const find = (label: string) => elements(screen.harness.value()).find(
    (node) => node.props.accessibilityLabel === label,
  );
  find("Create account")!.props.onPress();
  screen.emitFocus("blur");
  screen.emitFocus("focus");
  opening.resolve({ type: "opened" });
  await screen.harness.settle();
  assert.match(textContent(screen.harness.value()), /Complete registration/);
  const back = find("I'm back");
  assert.ok(back, "the ambiguous fast return must offer a manual return action");
  assert.ok(!back.props.disabled);
  back.props.onPress();
  await screen.harness.settle();
  assert.equal(find("I'm back"), undefined);
  assert.match(textContent(screen.harness.value()), /Back from the NyxID website/);
  const resend = elements(screen.harness.value()).find(
    (node) => node.type === "ResendVerificationEmail",
  );
  assert.equal(resend!.props.disabled, false);
  find("Create account")!.props.onPress();
  await screen.harness.settle();
  assert.equal(screen.registrationUrls.length, 2);
  assert.deepEqual(screen.sessions, []);
  assert.deepEqual(screen.calls, []);
});
