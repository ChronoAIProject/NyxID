import assert from "node:assert/strict";
import test from "node:test";
import { StackActions } from "@react-navigation/routers";
import { translate } from "../../i18n/translate";
import type { Language } from "../../i18n/language";
import { URL, fileURLToPath } from "node:url";
import { deferred, hookHarness } from "../assistant/assistantHookTestHarness";
import { formatAuthDeviceUserCode, normalizeAuthDeviceUserCode } from "./deviceUserCode";

type Element = { type: unknown; props: Record<string, any> };
function elements(root: Element): Element[] {
  return [root, ...[root.props.children].flat(Infinity).flatMap((child) =>
    child && typeof child === "object" && "props" in child ? elements(child) : [],
  )];
}

function setup({ inSheet = true, scanner = true, reduced = false, authenticated = true, userCode, previewRequest, decisionRequest, canGoBack = true, platform = "ios", stagingScan = false, browserRequest, stagingKind = "device" }:
  { inSheet?: boolean; scanner?: boolean; reduced?: boolean; authenticated?: boolean; userCode?: string; canGoBack?: boolean;
    previewRequest?: (code: string) => Promise<unknown>;
    decisionRequest?: () => Promise<void>; platform?: "ios" | "android"; stagingScan?: boolean; browserRequest?: () => Promise<void>; stagingKind?: "device" | "agent-key" } = {}) {
  let reducedMotion = reduced;
  let linkedCode = userCode;
  let primaryGeneration = 0;
  let primaryAccount: string | null = "primary";
  const accountListeners = new Set<() => void>();
  let browserDismissals = 0;
  let browserLaunches = 0;
  let language: Language = "en";
  const navigationCalls: unknown[] = [];
  const previews: { code: string }[] = [];
  const decisions: string[] = [];
  const stagingDecisions: { action: string; code: string; binding: unknown }[] = [];
  let keyboardVisible = false;
  let keyboardDismissals = 0;
  let readingModalInsets = false;
  const modalInsets = { top: 45, bottom: 34 };
  // Render the local ManualCodeModal with the actual screen; native boundaries
  // remain inert elements, so its hook and visible/animation props are exercised.
  const jsx = (type: any, props: Record<string, unknown>): Element => {
    if (typeof type !== "function") return { type, props };
    // JSX forms child elements before a provider is rendered. Defer the
    // content under the native provider so its hooks see that provider.
    if (type.name === "ManualCodeContent") return { type, props };
    return type(props);
  };
  const harness = hookHarness<Element>({
    "./stagingQr": {
      checkStagingQrEligibility: async () => "eligible",
      openStagingBrowser: async (_code: string, _kind: string, guard: () => void) => { browserLaunches++; guard(); await browserRequest?.(); guard(); },
      dismissStagingBrowser() { browserDismissals++; },
    },
    "../../lib/auth/sessionStore": { authSessionGeneration: () => primaryGeneration },
    "../../lib/auth/authAccount": { getAuthAccountId: () => primaryAccount, subscribeAuthAccount: (listener: () => void) => { accountListeners.add(listener); return () => accountListeners.delete(listener); } },
    "react/jsx-runtime": { jsx, jsxs: jsx, Fragment: "Fragment" },
    "@react-navigation/routers": { StackActions },
    "../../i18n/LanguageProvider": { useAppLanguage: () => ({ t: (phrase: string) => translate(language, phrase) }) },
    "react-native": {
      ...Object.fromEntries([
        "View", "Text", "TextInput", "Pressable", "ScrollView", "Modal",
        "KeyboardAvoidingView", "ActivityIndicator",
      ].map((name) => [name, name])),
      Platform: { OS: platform },
      AppState: { addEventListener: () => ({ remove() {} }) },
      Keyboard: {
        isVisible: () => keyboardVisible,
        dismiss: () => { keyboardDismissals++; keyboardVisible = false; },
      },
    },
    "react-native-safe-area-context": {
      SafeAreaProvider: (props: any) => {
        const context = props.children;
        assert.equal(context.type, "WorkspaceSheetProvider");
        assert.equal(context.props.value, null);
        const content = context.props.children;
        readingModalInsets = true;
        try {
          return { type: "SafeAreaProvider", props: { children: content.type(content.props) } };
        } finally {
          readingModalInsets = false;
        }
      },
      useSafeAreaInsets: () => readingModalInsets ? modalInsets : { top: 0, bottom: 0 },
    },
    "lucide-react-native": Object.fromEntries([
      "ChevronDown", "ChevronLeft", "ChevronUp", "Info", "ScanQrCode", "X",
    ].map((name) => [name, name])),
    "../../app/WorkspaceHeader": {
      WorkspaceSheetContext: { Provider: "WorkspaceSheetProvider" },
      useWorkspaceSheet: () => inSheet ? {} : null,
      useWorkspaceBack: () => {},
    },
    "../../app/navigationHierarchy": { workspaceNavigateAction: () => ({}) },
    "../../components/PrimaryButton": { PrimaryButton: "PrimaryButton" },
    "./AuthSubmitButton": { AuthSubmitButton: "PrimaryButton" },
    "../../components/ScreenContainer": { ScreenContainer: "ScreenContainer" },
    "../../components/workspace/KeyboardViewport": { KeyboardViewport: "KeyboardViewport" },
    "../../components/icons/empty-state/MagicKeyIllustration": { MagicKeyIllustration: "MagicKeyIllustration" },
    "../../components/icons/empty-state/RoadBarrierIllustration": { RoadBarrierIllustration: "RoadBarrierIllustration" },
    "../../lib/accessibility/useReducedMotion": { useReducedMotion: () => reducedMotion },
    "../../lib/api/errorMessages": { resolveAuthDeviceErrorMessage: () => "Error" },
    "../../lib/api/mobileApi": { mobileApi: {
      previewAuthDevice: (code: string) => {
        previews.push({ code });
        return previewRequest?.(code) ?? Promise.reject(new Error("No preview configured"));
      },
      approveAuthDevice: async () => { decisions.push("approve"); await decisionRequest?.(); },
      denyAuthDevice: async () => { decisions.push("deny"); },
    } },
    "../../lib/api/stagingPublicPreviewApi": {
      previewStagingRequest: async (code: string, kind: string) => {
        previews.push({ code });
        return { ...await previewRequest?.(code) as object, staging: kind };
      },
      stagingPreviewCooldownMs: () => 0,
    },
    "../../theme/designTokens": { spacing: { huge: 32 } },
    "./useAuthTheme": { useAuthTheme: () => ({ colors: {} }) },
    "./AuthTextInput": { AuthTextInput: "TextInput" },
    "./deviceLoginStyles": { createDeviceLoginStyles: () => ({}) },
    "./AuthSessionContext": { useAuthSession: () => ({ isAuthenticated: authenticated }) },
    "../../lib/api/agentKeyLoginApi": { agentKeyLoginApi: { preview: async () => { throw new Error("Not an Agent Key request"); } } },
    "../../lib/api/baseUrl": { getApiBaseUrl: () => "https://api.example.test/api/v1" },
    "./useUncertainLoginPreview": { useUncertainLoginPreview: () => ({ reset() {} }) },
    "./useLoginRequestResume": { useLoginRequestResume: () => {} },
    "./useLoginRequestHandoff": { useLoginRequestHandoff: () => () => true },
    "./useLoginPreviewCooldown": { useLoginPreviewCooldown: () => ({ coolingDown: false, sync() {} }) },

    "./useMfaStepUp": { useMfaStepUp: () => ({ busy: false, prompt: null }) },
    "./DeviceCodeScanner": { DeviceCodeScanner: "DeviceCodeScanner" },
    "./deviceUserCode": {
      formatAuthDeviceUserCode,
      normalizeAuthDeviceUserCode,
    },
  }, { Date });
  for (const name of ["./loginRequestErrors", "./loginRequestResolver", "./LoginRequestTerminalView"]) {
    harness.mock(name, harness.load(fileURLToPath(new URL(`${name}.${name.includes("View") ? "tsx" : "ts"}`, import.meta.url))));
  }
  const { DeviceLoginScreen } = harness.load(
    fileURLToPath(new URL("./DeviceLoginScreen.tsx", import.meta.url)),
  ) as { DeviceLoginScreen: (props: unknown) => Element };
  const navigation = {
      canGoBack: () => canGoBack,
      dispatch: (action: unknown) => navigationCalls.push(action),
      navigate: (name: string) => navigationCalls.push({ navigate: name }),
      goBack: () => navigationCalls.push({ back: true }),
      setParams: () => {},
  };
  harness.mount(() => DeviceLoginScreen({
    navigation,
    route: { params: { start_scanner: scanner, user_code: linkedCode, staging_scan: stagingScan, staging_kind: stagingKind } },
  }));
  function find(type: string) {
    const found = elements(harness.value()).find((item) => item.type === type);
    assert.ok(found, `Missing ${type}`);
    return found;
  }
  return {
    browserLaunches: () => browserLaunches,
    browserDismissals: () => browserDismissals,
    changeAccount: () => { primaryGeneration++; primaryAccount = "replacement"; for (const listener of accountListeners) listener(); harness.render(); },
    harness, find, previews, decisions, stagingDecisions, navigationCalls,
    keyboard: (visible: boolean) => { keyboardVisible = visible; },
    keyboardDismissals: () => keyboardDismissals,
    setLanguage(value: Language) { language = value; harness.render(); },
    setCode(value: string) { linkedCode = value; harness.render(); },
    setReducedMotion(value: boolean) { reducedMotion = value; harness.render(); },
  };
}

test("manual code modal follows reduced motion on entry and while open", () => {
  for (const reduced of [false, true]) {
    const env = setup({ reduced });
    assert.equal(env.find("Modal").props.visible, false);
    env.find("DeviceCodeScanner").props.onManualEntry();
    env.harness.flush();
    assert.equal(env.find("Modal").props.visible, true);
    assert.equal(env.find("Modal").props.animationType, reduced ? "none" : "slide");
    env.setReducedMotion(!reduced);
    assert.equal(env.find("Modal").props.animationType, reduced ? "slide" : "none");
    const close = elements(env.harness.value()).find(
      (item) => item.type === "Pressable" && item.props.accessibilityLabel === "Close manual code entry",
    );
    assert.ok(close);
    close.props.onPress();
    env.harness.flush();
    assert.equal(env.find("Modal").props.visible, false);
    env.harness.unmount();
  }
});

test("Android manual-code Back hides the keyboard before closing and keeps the code", () => {
  const env = setup({ platform: "android" });
  env.find("DeviceCodeScanner").props.onManualEntry();
  env.harness.flush();
  const input = () => elements(env.harness.value()).find((item) => item.type === "TextInput" && item.props.accessibilityLabel === "Login code")!;
  input().props.onChangeText("ABCD-EFGH");
  env.harness.flush();
  env.keyboard(true);
  env.find("Modal").props.onRequestClose();
  env.harness.flush();
  assert.equal(env.keyboardDismissals(), 1);
  assert.equal(env.find("Modal").props.visible, true);
  assert.equal(input().props.value, "ABCD-EFGH");
  assert.deepEqual(env.navigationCalls, []);
  const scroller = elements(env.find("KeyboardViewport")).find((item) => item.type === "ScrollView")!;
  assert.equal(scroller.props.keyboardShouldPersistTaps, "handled");
  assert.equal(scroller.props.automaticallyAdjustKeyboardInsets, false);
  env.find("Modal").props.onRequestClose();
  env.harness.flush();
  assert.equal(env.find("Modal").props.visible, false);
  env.harness.unmount();
});

const pendingPreview = (label: string) => ({
  status: "pending",
  client_label: label,
  client_kind: "browser",
  seconds_remaining: 600,
  initiated_at: new Date().toISOString(),
  expires_at: new Date(Date.now() + 600_000).toISOString(),
});

test("opening a login link loads its review without approving or denying", async () => {
  const env = setup({ userCode: "abcd-efgh", previewRequest: async () => pendingPreview("Browser request") });
  await env.harness.settle();
  assert.deepEqual(env.previews.map((request) => request.code), ["ABCDEFGH"]);
  assert.equal(elements(env.harness.value()).some((item) => item.props.children === "Browser request"), true);
  assert.equal(elements(env.harness.value()).some((item) => item.type === "DeviceCodeScanner"), false);
  assert.deepEqual(env.decisions, []);
  env.harness.unmount();
});

test("a newer login link rejects the older preview response", async (context) => {
  let now = Date.now();
  context.mock.method(Date, "now", () => now);
  const first = deferred<unknown>();
  const second = deferred<unknown>();
  const env = setup({ userCode: "ABCD-EFGH", previewRequest: (code) => code === "ABCDEFGH" ? first.promise : second.promise });
  now += 1000;
  env.setCode("JKMN-PQRS");
  second.resolve(pendingPreview("New browser"));
  await env.harness.settle();
  first.resolve(pendingPreview("Old browser"));
  await env.harness.settle();
  const text = elements(env.harness.value()).map((item) => item.props.children);
  assert.equal(text.includes("New browser"), true);
  assert.equal(text.includes("Old browser"), false);
  assert.deepEqual(env.decisions, []);
  env.harness.unmount();
});

test("a signed-out link shows the request and requires sign-in before a decision", async () => {
  const env = setup({ authenticated: false, userCode: "ABCD-EFGH", previewRequest: async () => pendingPreview("Browser") });
  await env.harness.settle();
  const nodes = elements(env.harness.value());
  assert.ok(nodes.some((item) => item.props.label === "Sign in"));
  assert.equal(nodes.some((item) => item.props.label === "Approve full account session"), false);
  assert.deepEqual(env.decisions, []);
  env.harness.unmount();
});

test("a new link during approval waits for that decision, then can load its own review", async (context) => {
  let now = Date.now();
  context.mock.method(Date, "now", () => now);
  const decision = deferred<void>();
  const env = setup({ userCode: "ABCD-EFGH", previewRequest: async (code) => pendingPreview(code), decisionRequest: () => decision.promise });
  await env.harness.settle();
  now += 1000;
  const approve = elements(env.harness.value()).find((item) => item.props.label === "Approve full account session");
  assert.ok(approve);
  approve.props.onPress();
  env.setCode("JKMN-PQRS");
  await env.harness.settle();
  assert.equal(env.previews.length, 1, "a new link cannot replace an in-flight decision");
  decision.resolve();
  await env.harness.settle();
  assert.ok(elements(env.harness.value()).some((item) => item.props.children === "Login approved"));
  const done = elements(env.harness.value()).find((item) => item.props.label === "Done");
  assert.ok(done);
  now += 1000;
  done.props.onPress();
  await env.harness.settle();
  assert.deepEqual(env.previews.map(({code}) => code), ["ABCDEFGH", "JKMNPQRS"]);
  assert.deepEqual(env.decisions, ["approve"]);
  env.harness.unmount();
});

test("invalid and expired login links never become approvals", async () => {
  const invalid = setup({ userCode: "bad" });
  await invalid.harness.settle();
  assert.deepEqual(invalid.previews, []);
  assert.equal(elements(invalid.harness.value()).some((item) => item.props.children === "Enter a valid eight-character login code."), true);
  invalid.harness.unmount();
  const expired = setup({ userCode: "ABCD-EFGH", previewRequest: async () => ({ status: "expired" }) });
  await expired.harness.settle();
  assert.equal(elements(expired.harness.value()).some((item) => item.props.children === "This login request has expired. Start a new request on the requesting device."), true);
  assert.deepEqual(expired.decisions, []);
  expired.harness.unmount();
});

test("QR sheet entry hides scanner Back and keeps manual entry dismissible", () => {
  const env = setup();
  assert.equal(env.find("DeviceCodeScanner").props.showHeader, false);
  env.find("DeviceCodeScanner").props.onManualEntry();
  env.harness.flush();
  assert.equal(elements(env.harness.value()).some(
    (item) => item.props.accessibilityLabel === "Back" || item.props.label === "Back",
  ), false);
  assert.ok(elements(env.harness.value()).some((item) => item.type === "X"));
  env.harness.unmount();
});

test("device login content suppresses Back only when rendered inside the sheet", () => {
  for (const inSheet of [false, true]) {
    const env = setup({ inSheet, scanner: false });
    assert.equal(elements(env.harness.value()).some(
      (item) => item.type === "Pressable" && item.props.accessibilityLabel === "Back",
    ), !inSheet);
    env.harness.unmount();
  }
});

for (const status of ["pending", "denied", "invalid", "expired"]) {
  test(`abandoning a cold signed-out ${status} request replaces it with Auth`, async () => {
    const env = setup({
      authenticated: false, inSheet: false, scanner: false, canGoBack: false,
      userCode: status === "invalid" ? "bad" : "ABCD-EFGH",
      previewRequest: async () => ({ ...pendingPreview("Browser"), status }),
    });
    await env.harness.settle();
    const exit = elements(env.harness.value()).find((item) =>
      ["denied", "expired"].includes(status) ? item.props.label === "Done" : item.props.accessibilityLabel === "Back",
    );
    assert.ok(exit);
    exit.props.onPress();
    assert.deepEqual(env.navigationCalls, [StackActions.replace("Auth")]);
    assert.deepEqual(env.decisions, []);
    env.harness.unmount();
  });
}

test("intentional sign-in pushes Auth to preserve the request, while Back uses existing history", async () => {
  const env = setup({ authenticated: false, inSheet: false, scanner: false, userCode: "ABCD-EFGH", previewRequest: async () => pendingPreview("Browser") });
  await env.harness.settle();
  const signIn = elements(env.harness.value()).find((item) => item.props.label === "Sign in");
  assert.ok(signIn);
  signIn.props.onPress();
  assert.deepEqual(env.navigationCalls, [{ navigate: "Auth" }]);
  const back = elements(env.harness.value()).find((item) => item.props.accessibilityLabel === "Back");
  assert.ok(back);
  back.props.onPress();
  assert.deepEqual(env.navigationCalls.at(-1), { back: true });
  env.harness.unmount();
});

test("approved and denied completion copy follows the current app language together", async (context) => {
  let now = Date.now();
  context.mock.method(Date, "now", () => now);
  for (const approved of [true, false]) {
    const env = setup({ userCode: "ABCD-EFGH", previewRequest: async () => ({ ...pendingPreview("Browser"), status: approved ? "pending" : "denied" }) });
    await env.harness.settle();
    if (approved) {
      now += 1000;
      const approve = elements(env.harness.value()).find((item) => item.props.label === "Approve full account session");
      assert.ok(approve);
      approve.props.onPress();
      await env.harness.settle();
    }
    for (const language of ["en", "zh-CN", "zh-TW"] as const) {
      env.setLanguage(language);
      const nodes = elements(env.harness.value());
      const title = approved ? "Login approved" : "Request denied";
      assert.ok(nodes.some((item) => item.props.children === translate(language, title)));
      assert.ok(nodes.some((item) => item.props.label === translate(language, "Done")));
      if (approved) assert.ok(nodes.some((item) => item.props.children === translate(language, "Return to your browser to continue.")));
      if (language !== "en") assert.notEqual(translate(language, title), title, "completion needs a catalog entry");
    }
    env.harness.unmount();
  }
});

for (const kind of ["browser", "cli", "unknown"] as const) {
  test(`successful ${kind} approval shows the appropriate localized return instruction`, async (context) => {
    let now = Date.now();
    context.mock.method(Date, "now", () => now);
    const env = setup({ userCode: "ABCD-EFGH", previewRequest: async () => ({ ...pendingPreview("Requester"), client_kind: kind }) });
    await env.harness.settle();
    now += 1000;
    const approve = elements(env.harness.value()).find((item) => item.props.label === "Approve full account session");
    assert.ok(approve);
    approve.props.onPress();
    await env.harness.settle();
    const browser = "Return to your browser to continue.";
    const generic = "Return to where you started signing in.";
    const instruction = kind === "browser" ? browser : generic;
    for (const language of ["en", "zh-CN", "zh-TW"] as const) {
      env.setLanguage(language);
      const nodes = elements(env.harness.value());
      assert.ok(nodes.some((item) => item.props.children === translate(language, instruction)));
      assert.equal(nodes.some((item) => item.props.children === translate(language, kind === "browser" ? generic : browser)), false);
      if (language !== "en") assert.notEqual(translate(language, instruction), instruction);
    }
    assert.deepEqual(env.decisions, ["approve"]);
    env.harness.unmount();
  });
}

test("manual code reads full-window safe-area values from its native Modal for both opener contexts", () => {
  for (const inSheet of [true, false]) {
    for (const platform of ["android", "ios"] as const) {
      const env = setup({ inSheet, platform });
      env.find("DeviceCodeScanner").props.onManualEntry();
      env.harness.flush();
      const provider = elements(env.find("Modal")).find((node) => node.type === "SafeAreaProvider")!;
      const root = elements(provider).find((node) => node.props.accessibilityViewIsModal)!;
      const scroll = elements(root).find((node) => node.type === "ScrollView")!;
      assert.equal(root.props.style[1].paddingTop, 45);
      assert.equal(scroll.props.contentContainerStyle[1].paddingBottom, 34);
      assert.equal(scroll.props.automaticallyAdjustKeyboardInsets, false);
      assert.equal(scroll.props.keyboardDismissMode, platform === "ios" ? "interactive" : "none");
      env.harness.unmount();
    }
  }
});


test("staging review names the environment and requires independent browser authentication", async (context) => {
  let now = Date.now();
  context.mock.method(Date, "now", () => now);
  const env = setup({ stagingScan: true, userCode: "ABCD-EFGH", previewRequest: async () => pendingPreview("Browser") });
  context.after(() => env.harness.unmount());
  await env.harness.settle();
  const nodes = elements(env.harness.value());
  assert.ok(nodes.some((node) => node.props.children === "staging.nyxid.ai"));
  assert.ok(nodes.some((node) => node.props.label === "Continue to staging"));
  assert.equal(nodes.some((node) => ["Reject", "Approve full account session", "Approve staging account session"].includes(node.props.label)), false);
  now += 750;
  await nodes.find((node) => node.props.label === "Continue to staging")!.props.onPress();
  await env.harness.settle();
  assert.deepEqual(env.decisions, []);
  assert.ok(elements(env.harness.value()).some((node) => node.props.label === "Continue to staging"), "dismissal of pending browser must preserve review");
});

test("a local request cannot claim the trusted staging environment through requester hints", async () => {
  const env = setup({ userCode: "ABCD-EFGH", previewRequest: async () => ({
    ...pendingPreview("staging.nyxid.ai"), client_origin: "https://staging.nyxid.ai",
  }) });
  await env.harness.settle();
  const nodes = elements(env.harness.value());
  assert.equal(nodes.some((node) => node.props.children === "Sign-in environment"), false);
  assert.ok(nodes.some((node) => node.props.label === "Approve full account session"));
  assert.equal(nodes.some((node) => node.props.label === "Approve staging account session"), false);
  env.harness.unmount();
});

test("review groups client and request details before actions and disclosures never decide a request", async (t) => {
  const env = setup({ userCode: "ABCD-EFGH", previewRequest: async () => ({
    ...pendingPreview("Browser request"),
    client_app: "Chrome 127",
    client_platform: "macOS",
    client_timezone: "UTC",
    client_screen_width: 1440,
    client_screen_height: 900,
    client_device_pixel_ratio: null,
    client_hardware_concurrency: 8,
    client_device_memory: 16,
    client_user_agent: "Example browser user agent",
  }) });
  t.after(() => env.harness.unmount());
  await env.harness.settle();
  let nodes = elements(env.harness.value());
  const approve = nodes.findIndex((node) => node.props.label === "Approve full account session");
  const disclosure = nodes.findIndex((node) => node.props.accessibilityLabel === "Show more details");
  assert.ok(disclosure >= 0 && approve > disclosure);
  assert.ok(nodes.some((node) => node.props.label === "Reject"));
  assert.ok(nodes.some((node) => node.props.children === "ABCD-EFGH"));
  assert.ok(nodes.some((node) => node.props.children === "Expires in"));
  assert.ok(nodes.some((node) => node.props.children === "Chrome 127 · macOS"));
  assert.ok(nodes.some((node) => node.props.children === "Requested"));
  assert.ok(nodes.some((node) => node.props.children === "Timezone"));
  for (const label of ["Platform", "Screen", "Processor", "Memory", "Raw user agent"]) {
    assert.equal(nodes.some((node) => node.props.children === label), false);
  }
  nodes[disclosure]!.props.onPress();
  env.harness.flush();
  nodes = elements(env.harness.value());
  assert.ok(nodes.some((node) => node.props.children === "1440 x 900 CSS px"));
  assert.ok(nodes.some((node) => node.props.children === "16 GB"));
  const expanded = nodes.find((node) => node.props.accessibilityLabel === "Hide more details")!;
  assert.equal(expanded.props.accessibilityState.expanded, true);
  nodes.find((node) => node.props.accessibilityLabel === "Show raw user agent")!.props.onPress();
  env.harness.flush();
  assert.ok(elements(env.harness.value()).some((node) => node.props.children === "Example browser user agent"));
  expanded.props.onPress();
  env.harness.flush();
  assert.equal(elements(env.harness.value()).some((node) => node.props.children === "Example browser user agent"), false);
  assert.deepEqual(env.decisions, []);
});

test("collapsed review retains origin, timezone and unverified-requester warnings before approval", async (t) => {
  const env = setup({ userCode: "ABCD-EFGH", previewRequest: async () => ({
    ...pendingPreview("Browser request"),
    initiating_origin_status: "mismatched", initiating_origin: "https://another.example",
    client_timezone: "UTC", client_timezone_matches_ip: false,
    client_ip_attribution: "unverified", client_ip: "198.51.100.23",
  }) });
  t.after(() => env.harness.unmount());
  await env.harness.settle();
  const nodes = elements(env.harness.value());
  const approve = nodes.findIndex((node) => node.props.label === "Approve full account session");
  for (const value of ["another.example", "Not verified", "Timezone"]) {
    const index = nodes.findIndex((node) => node.props.children === value);
    assert.ok(index >= 0 && index < approve, value);
  }
  assert.ok(nodes.some((node) => typeof node.props.children === "string" && node.props.children.includes("IP location")));
  assert.ok(nodes.some((node) => node.props.children === "Reject if anything looks unfamiliar."));
  assert.ok(nodes.some((node) => node.props.children === "A full account session grants account, service, credential, and organization access."));
  assert.deepEqual(env.decisions, []);
});

test("a replacement request starts compact and clears the previous raw-user-agent disclosure", async (t) => {
  let now = Date.now();
  t.mock.method(Date, "now", () => now);
  const env = setup({ userCode: "ABCD-EFGH", previewRequest: async (code) => ({
    ...pendingPreview(code), client_user_agent: "Example browser user agent",
  }) });
  t.after(() => env.harness.unmount());
  await env.harness.settle();
  elements(env.harness.value()).find((node) => node.props.accessibilityLabel === "Show more details")!.props.onPress();
  env.harness.flush();
  elements(env.harness.value()).find((node) => node.props.accessibilityLabel === "Show raw user agent")!.props.onPress();
  env.harness.flush();
  now += 1000;
  env.setCode("JKMN-PQRS");
  await env.harness.settle();
  let nodes = elements(env.harness.value());
  assert.ok(nodes.some((node) => node.props.children === "JKMN-PQRS"));
  assert.equal(nodes.some((node) => node.props.children === "Example browser user agent"), false);
  nodes.find((node) => node.props.accessibilityLabel === "Show more details")!.props.onPress();
  env.harness.flush();
  nodes = elements(env.harness.value());
  assert.ok(nodes.some((node) => node.props.accessibilityLabel === "Show raw user agent"));
  assert.deepEqual(env.decisions, []);
});

for (const status of ["pending", "approved", "delivered", "denied", "expired"]) {
  test(`staging browser dismissal uses public ${status} status without claiming native approval`, async (t) => {
    let now = Date.now(); t.mock.method(Date, "now", () => now);
    let reads = 0;
    const env = setup({ stagingScan: true, stagingKind: "agent-key", userCode: "ABCD-EFGH", previewRequest: async () => ({ ...pendingPreview("Staging agent"), status: reads++ === 0 ? "pending" : status }) });
    t.after(() => env.harness.unmount()); await env.harness.settle(); now += 1000;
    elements(env.harness.value()).find((node) => node.props.label === "Continue to staging")!.props.onPress();
    await env.harness.settle();
    assert.equal(env.browserLaunches(), 1); assert.equal(reads, 2);
    const nodes = elements(env.harness.value());
    assert.equal(nodes.some((node) => node.props.children === "Login approved"), false);
    assert.equal(nodes.some((node) => node.props.label === "Continue to staging"), status === "pending");
    if (status !== "pending") assert.ok(nodes.some((node) => node.props.label === "Done"));
    assert.deepEqual(env.decisions, []);
  });
}
for (const invalidate of ["account", "replacement", "unmount"] as const) {
  test(`staging browser is dismissed on ${invalidate} and drops stale completion`, async (t) => {
    let now = Date.now(); t.mock.method(Date, "now", () => now);
    const browser = deferred<void>();
    const env = setup({ stagingScan: true, userCode: "ABCD-EFGH", previewRequest: async () => pendingPreview("Staging"), browserRequest: () => browser.promise });
    await env.harness.settle(); now += 1000;
    const button = elements(env.harness.value()).find((node) => node.props.label === "Continue to staging")!;
    button.props.onPress(); button.props.onPress(); await env.harness.settle();
    assert.equal(env.browserLaunches(), 1);
    if (invalidate === "account") env.changeAccount();
    if (invalidate === "replacement") { now += 1000; env.setCode("JKMN-PQRS"); }
    if (invalidate === "unmount") env.harness.unmount();
    assert.equal(env.browserDismissals(), 1);
    browser.resolve(); if (invalidate !== "unmount") await env.harness.settle();
    assert.deepEqual(env.decisions, []);
    if (invalidate !== "unmount") env.harness.unmount();
  });
}

test("staging browser launch failure leaves a retryable review and makes no decision", async (t) => {
  let now = Date.now(); t.mock.method(Date, "now", () => now);
  const env = setup({ stagingScan: true, userCode: "ABCD-EFGH", previewRequest: async () => pendingPreview("Staging"), browserRequest: async () => { throw new Error("launch failed"); } });
  t.after(() => env.harness.unmount()); await env.harness.settle(); now += 1000;
  elements(env.harness.value()).find((node) => node.props.label === "Continue to staging")!.props.onPress();
  await env.harness.settle();
  const nodes = elements(env.harness.value());
  assert.ok(nodes.some((node) => node.props.label === "Continue to staging" && !node.props.loading));
  assert.equal(env.previews.length, 1); assert.deepEqual(env.decisions, []);
});
