import type { ExpoConfig, ConfigContext } from "expo/config";

// eslint-disable-next-line @typescript-eslint/no-require-imports
const {
  loadEnv,
  resolveProfile,
  appIdentity,
  performanceLaunchBinding,
} = require("./scripts/lib/load-env");
// eslint-disable-next-line @typescript-eslint/no-require-imports
const { buildNativeLinks } = require("./scripts/lib/native-links");

export default ({ config }: ConfigContext): ExpoConfig => {
  const appEnv = (process.env.APP_ENV ?? "dev") as "dev" | "prod";
  const env = loadEnv();
  const r = resolveProfile(appEnv, env, {
    warnOnFrontendUrlFallback: true,
  });
  const ident = appIdentity(env);
  const launchBinding = performanceLaunchBinding(r);

  // Keep public env inputs covered by the profile/identity cache key in metro.config.js.
  process.env.EXPO_PUBLIC_API_BASE_URL = r.apiBaseUrl;
  process.env.EXPO_PUBLIC_FRONTEND_URL = r.frontendUrl;
  process.env.EXPO_PUBLIC_LEGAL_BASE_URL = r.legalBaseUrl;
  process.env.EXPO_PUBLIC_NEW_API_BASE_URL = r.newApiBaseUrl;
  process.env.EXPO_PUBLIC_NEW_FRONTEND_URL = r.newFrontendUrl;
  process.env.EXPO_PUBLIC_NEW_LEGAL_BASE_URL = r.newLegalBaseUrl;
  process.env.EXPO_PUBLIC_LOGIN_API_ORIGINS = r.loginApiOrigins.join(",");
  process.env.EXPO_PUBLIC_UNIVERSAL_LINK_HOST = r.universalLinkHost;
  process.env.EXPO_PUBLIC_APP_SCHEME = ident.scheme;
  process.env.EXPO_PUBLIC_ALLOWED_EMAILS = r.allowedEmails;
  process.env.EXPO_PUBLIC_DEV_MODE = appEnv === "dev" ? "true" : "false";

  const { associatedDomains, androidIntentFilters } = buildNativeLinks({
    associatedUrls: r.associatedUrls,
    androidHttpsAppLinks: r.androidHttpsAppLinks,
    universalLinkHost: r.universalLinkHost,
    universalLinkPathPrefix: r.universalLinkPathPrefix,
    scheme: ident.scheme,
  });

  return {
    ...config,
    name: ident.name,
    slug: ident.slug,
    scheme: ident.scheme,
    version: ident.version,
    orientation: "portrait",
    icon: "./assets/icon.png",
    userInterfaceStyle: "automatic",
    locales: {
      "zh-Hans": "./locales/zh-Hans.json",
      "zh-Hant": "./locales/zh-Hant.json",
    },
    assetBundlePatterns: ["**/*"],
    ios: {
      supportsTablet: true,
      requireFullScreen: false,
      bundleIdentifier: r.iosBundleId,
      buildNumber: r.iosBuildNumber,
      associatedDomains,
      infoPlist: {
        NyxPerformanceLaunchBinding: launchBinding,
        UIBackgroundModes: ["audio", "fetch", "remote-notification"],
        ITSAppUsesNonExemptEncryption: false,
        UISupportedInterfaceOrientations: [
          "UIInterfaceOrientationPortrait",
          "UIInterfaceOrientationLandscapeLeft",
          "UIInterfaceOrientationLandscapeRight",
        ],
        "UISupportedInterfaceOrientations~ipad": [
          "UIInterfaceOrientationPortrait",
          "UIInterfaceOrientationPortraitUpsideDown",
          "UIInterfaceOrientationLandscapeLeft",
          "UIInterfaceOrientationLandscapeRight",
        ],
        // Bundle resolves the device-qualified value before Expo reads its default.
        // iPhone keeps the plugin's portrait default; iPad follows its window.
        "EXDefaultScreenOrientationMask~ipad": "UIInterfaceOrientationMaskAll",
        NSCameraUsageDescription:
          "Allow NyxID to scan login approval QR codes and take photos to attach in chats.",
        NSMicrophoneUsageDescription:
          "Allow NyxID to use your microphone for dictation and voice conversations.",
        NSPhotoLibraryAddUsageDescription:
          "Allow NyxID to save images you choose from chats to your photo library.",
      },
    },
    android: {
      package: r.androidPackage,
      versionCode: Number(r.androidVersionCode),
      ...(r.androidGoogleServicesFile
        ? { googleServicesFile: r.androidGoogleServicesFile }
        : {}),
      permissions: [
        "android.permission.CAMERA",
        "android.permission.RECORD_AUDIO",
        // Chromium WebView requires both audio permissions to expose a microphone.
        "android.permission.MODIFY_AUDIO_SETTINGS",
      ],
      blockedPermissions: [
        "android.permission.READ_EXTERNAL_STORAGE",
        "android.permission.WRITE_EXTERNAL_STORAGE",
      ],
      adaptiveIcon: {
        foregroundImage: "./assets/adaptive-icon.png",
        backgroundColor: "#07060e",
      },
      intentFilters: androidIntentFilters,
    },
    plugins: [
      "./plugins/withFontScaleChanges",
      ["./plugins/withPerformanceLaunchBinding", { binding: launchBinding }],
      "./plugins/withVoiceAudio",
      "./plugins/withSceneLifecycle",
      "./plugins/withWatchCompanion",
      [
        "./plugins/withAndroidGoogleServicesValidation",
        {
          file: r.androidGoogleServicesFile,
          androidPackage: r.androidPackage,
        },
      ],
      ["expo-screen-orientation", { initialOrientation: "PORTRAIT_UP" }],
      [
        "expo-image-picker",
        {
          photosPermission:
            "Allow NyxID to attach photos you choose from your library to chats.",
          cameraPermission:
            "Allow NyxID to scan login approval QR codes and take photos to attach in chats.",
          microphonePermission:
            "Allow NyxID to use your microphone for dictation and voice conversations.",
        },
      ],
      "expo-secure-store",
      [
        "expo-splash-screen",
        {
          image: "./assets/adaptive-icon.png",
          backgroundColor: "#07060e",
          imageWidth: 220,
          resizeMode: "contain",
        },
      ],
      [
        "expo-notifications",
        {
          enableBackgroundRemoteNotifications: true,
          icon: "./assets/notification-icon.png",
          color: "#9775fa",
          androidMode: "default",
          defaultChannel: "approvals",
        },
      ],
      "expo-font",
      "expo-web-browser",
      "expo-sharing",
      [
        "expo-speech-recognition",
        {
          microphonePermission:
            "Allow NyxID to use your microphone for dictation and voice conversations.",
          speechRecognitionPermission:
            "Allow NyxID to turn your speech into text for messages. Recognition runs on your iPhone when available.",
        },
      ],
      [
        "expo-camera",
        {
          cameraPermission:
            "Allow NyxID to scan login approval QR codes and take photos to attach in chats.",
          microphonePermission:
            "Allow NyxID to use your microphone for dictation and voice conversations.",
          recordAudioAndroid: true,
        },
      ],
    ],
    extra: {
      crashArtifactId: process.env.NYXID_CRASH_ARTIFACT_ID,
      APP_ENV: appEnv,
      PERFORMANCE_LAUNCH_BINDING: launchBinding,
      PERFORMANCE_POSTHOG_TOKEN: r.performanceToken,
      PERFORMANCE_POSTHOG_HOST: r.performanceHost,
      TELEMETRY_DSN: r.telemetryDsn,
      TELEMETRY_HOST: r.telemetryHost,
      NYXID_SHARE_ANALYTICS: r.shareAnalytics,
    },
  };
};
