/**
 * Shared env loader + DEV↔PROD profile resolver.
 *
 * Consumed by app.config.ts and by every script under mobile/scripts/.
 * Loads .env.dev / .env.prod / .env.local from mobile/, merged with
 * process.env (later sources win). Then applies per-field bidirectional
 * fallback: active profile's value first, other profile's value as fallback.
 *
 * Fatal errors are thrown (not console.error'd) so callers control exit.
 */
const fs = require("fs");
const path = require("path");
const { loginApiOrigins } = require("./login-api-origins");

const MOBILE_ROOT = path.join(__dirname, "..", "..");

function parseEnvFile(file) {
  const p = path.join(MOBILE_ROOT, file);
  if (!fs.existsSync(p)) return {};
  const dotenv = require("dotenv");
  return dotenv.parse(fs.readFileSync(p));
}

function loadEnv() {
  return {
    ...parseEnvFile(".env.dev"),
    ...parseEnvFile(".env.prod"),
    ...parseEnvFile(".env.local"),
    ...process.env,
  };
}

function fatal(message) {
  throw new Error(
    "\n\n========================================\n" +
      message +
      "\n========================================\n",
  );
}

function readProfile(env, prefix) {
  const googleServicesKey = `${prefix}_GOOGLE_SERVICES_FILE`;
  const googleServicesFile =
    String(env[googleServicesKey] ?? "").trim() ||
    (prefix === "PROD" ? "./google-services.json" : "");

  return {
    apiBaseUrl: env[`${prefix}_API_BASE_URL`] || "",
    frontendUrl: env[`${prefix}_FRONTEND_URL`] || "",
    iosBundleId: env[`${prefix}_IOS_BUNDLE_ID`] || "",
    androidPackage: env[`${prefix}_ANDROID_PACKAGE`] || "",
    androidGoogleServicesFile: googleServicesFile,
    appleAscAppId: env[`${prefix}_APPLE_ASC_APP_ID`] || "",
    iosBuildNumber: env[`${prefix}_IOS_BUILD_NUMBER`] || "",
    androidVersionCode: env[`${prefix}_ANDROID_VERSION_CODE`] || "",
    universalLinkHost: env[`${prefix}_UNIVERSAL_LINK_HOST`] || "",
    universalLinkPathPrefix: env[`${prefix}_UNIVERSAL_LINK_PATH_PREFIX`] || "",
    legalBaseUrl: env[`${prefix}_LEGAL_BASE_URL`] || "",
    allowedEmails: env[`${prefix}_ALLOWED_EMAILS`] || "",
    telemetryDsn: env[`${prefix}_TELEMETRY_DSN`] || "",
    performanceToken: env[`${prefix}_PERFORMANCE_POSTHOG_TOKEN`] || "",
    performanceHost: env[`${prefix}_PERFORMANCE_POSTHOG_HOST`] || "",
    telemetryHost: env[`${prefix}_TELEMETRY_HOST`] || "",
    shareAnalytics: env[`${prefix}_SHARE_ANALYTICS`] || "",
  };
}

function validateAndroidGoogleServicesFile(file, androidPackage) {
  const absolutePath = path.isAbsolute(file)
    ? file
    : path.join(MOBILE_ROOT, file);
  if (!fs.existsSync(absolutePath)) {
    fatal(
      `Android Google Services file not found at ${file}. ` +
        `Set the matching ${androidPackage} Firebase config path in the active profile.`,
    );
  }

  let config;
  try {
    config = JSON.parse(fs.readFileSync(absolutePath, "utf8"));
  } catch {
    fatal(`Android Google Services file ${file} is not valid JSON.`);
  }

  const packages = (config && Array.isArray(config.client) ? config.client : [])
    .map((client) => client?.client_info?.android_client_info?.package_name)
    .filter((packageName) => typeof packageName === "string");
  if (!packages.includes(androidPackage)) {
    fatal(
      `Android Google Services file ${file} does not contain a client for ` +
        `${androidPackage}. Found: ${packages.join(", ") || "none"}. ` +
        `Register that Android package in Firebase and set the profile-specific ` +
        `GOOGLE_SERVICES_FILE path.`,
    );
  }
}

function matchingDefaultGoogleServicesFile(androidPackage) {
  const file = "./google-services.json";
  try {
    validateAndroidGoogleServicesFile(file, androidPackage);
    return file;
  } catch {
    return "";
  }
}

const NEW_DOMAIN_URLS = [
  ["apiBaseUrl", "PROD_NEW_API_BASE_URL"],
  ["frontendUrl", "PROD_NEW_FRONTEND_URL"],
  ["legalBaseUrl", "PROD_NEW_LEGAL_BASE_URL"],
];

// Production builds embed this second URL set when all three are configured;
// the NyxID admin flag `mobile:new-domains` selects between the sets at launch.
function readNewProductionDomains(env) {
  const values = NEW_DOMAIN_URLS.map(([, variable]) =>
    (env[variable] || "").trim(),
  );
  if (values.every((value) => !value)) return null;

  const domains = {};
  NEW_DOMAIN_URLS.forEach(([field, variable], index) => {
    const value = values[index];
    let url;
    try {
      url = new URL(value);
    } catch {
      fatal(
        `${variable} must be an absolute HTTPS URL. Set all three PROD_NEW_* URLs, or none.`,
      );
    }
    if (
      url.protocol !== "https:" ||
      url.username ||
      url.password ||
      url.search ||
      url.hash
    ) {
      fatal(
        `${variable} must be an HTTPS URL without credentials, a query, or a fragment.`,
      );
    }
    domains[field] = value;
  });
  return domains;
}

function validateFrontendAssociation(value, variable, production) {
  let url;
  try {
    url = new URL(value);
  } catch {
    fatal(`${variable} must be an absolute frontend origin for native app links.`);
  }
  if (
    !/^https?:\/\/[^/?#@\\\s]+(?:\/[^?#]*)?$/i.test(value) ||
    url.username || url.password || url.search || url.hash ||
    (production && url.protocol !== "https:")
  ) {
    fatal(`${variable} must use ${production ? "HTTPS" : "HTTP or HTTPS"} without credentials, a query, or a fragment for native app links.`);
  }
}

function resolveProfile(appEnv, env, options = {}) {
  if (appEnv !== "dev" && appEnv !== "prod") {
    fatal(`APP_ENV must be "dev" or "prod"; got "${appEnv}"`);
  }

  const linkOptIn =
    env[`${appEnv.toUpperCase()}_ANDROID_HTTPS_APP_LINKS`] || "false";
  if (!["true", "false"].includes(linkOptIn))
    fatal("ANDROID_HTTPS_APP_LINKS must be true or false");
  // This rollout selector is intentionally profile-local; do not use pick().
  const nativeLinkHostsVariable = `${appEnv.toUpperCase()}_NATIVE_LINK_HOSTS`;
  const nativeLinkHosts = env[nativeLinkHostsVariable] || "api";
  if (!["api", "api+frontend"].includes(nativeLinkHosts))
    fatal(`${nativeLinkHostsVariable} must be api or api+frontend`);
  const dev = readProfile(env, "DEV");
  const prod = readProfile(env, "PROD");
  if (env.PROD_USE_NEW_DOMAINS !== undefined) {
    console.warn(
      "[load-env] PROD_USE_NEW_DOMAINS is no longer read. The NyxID admin flag " +
        "mobile:new-domains selects the production domains at app launch.",
    );
  }
  const newDomains = appEnv === "prod" ? readNewProductionDomains(env) : null;

  if (!dev.apiBaseUrl && !prod.apiBaseUrl) {
    fatal(
      "FATAL: both DEV_API_BASE_URL and PROD_API_BASE_URL are empty.\n" +
        "Copy mobile/.env.example to mobile/.env.dev and/or mobile/.env.prod\n" +
        "and set API_BASE_URL at minimum.",
    );
  }

  const primary = appEnv === "dev" ? dev : prod;
  const fallback = appEnv === "dev" ? prod : dev;
  const fallbackName = appEnv === "dev" ? "PROD" : "DEV";

  if (!primary.apiBaseUrl) {
    console.warn(
      `[load-env] ${appEnv.toUpperCase()}_API_BASE_URL empty — falling back to ${fallbackName}_* values for missing fields.`,
    );
  }

  const pick = (k) => primary[k] || fallback[k] || "";
  const androidPackage = pick("androidPackage");
  // The ingest destination is profile-local and must be valid as a pair.
  const performance = performanceDestination(
    primary.performanceHost,
    primary.performanceToken,
  );
  const explicitFrontendUrl = pick("frontendUrl");
  const legalBaseUrl = pick("legalBaseUrl");
  const apiBaseUrl = pick("apiBaseUrl");
  const frontendUrl = explicitFrontendUrl || legalBaseUrl;
  if (nativeLinkHosts === "api+frontend" && !primary.frontendUrl) {
    const frontendVariable = `${appEnv.toUpperCase()}_FRONTEND_URL`;
    fatal(
      `${frontendVariable} must be explicitly configured when ` +
        `${nativeLinkHostsVariable}=api+frontend; the legal base URL cannot be claimed as a native association host.`,
    );
  }
  const loginOrigins = loginApiOrigins(appEnv, [apiBaseUrl, newDomains?.apiBaseUrl ?? ""]);
  const associatedUrls = [apiBaseUrl, newDomains?.apiBaseUrl ?? "", ...loginOrigins];
  if (nativeLinkHosts === "api+frontend") {
    validateFrontendAssociation(frontendUrl, `${appEnv.toUpperCase()}_FRONTEND_URL`, appEnv === "prod");
    if (newDomains)
      validateFrontendAssociation(newDomains.frontendUrl, "PROD_NEW_FRONTEND_URL", true);
    associatedUrls.push(frontendUrl, newDomains?.frontendUrl ?? "");
  }

  const resolved = {
    apiBaseUrl,
    loginApiOrigins: loginOrigins,
    frontendUrl,
    newApiBaseUrl: newDomains?.apiBaseUrl ?? "",
    newFrontendUrl: newDomains?.frontendUrl ?? "",
    newLegalBaseUrl: newDomains?.legalBaseUrl ?? "",
    iosBundleId: pick("iosBundleId"),
    androidPackage,
    // Preserve working dev profiles that predate the per-profile Firebase path.
    // An explicit empty path disables FCM; a mismatched default is never reused.
    androidGoogleServicesFile:
      appEnv === "dev" &&
      !Object.prototype.hasOwnProperty.call(env, "DEV_GOOGLE_SERVICES_FILE")
        ? matchingDefaultGoogleServicesFile(androidPackage)
        : primary.androidGoogleServicesFile,
    appleAscAppId: pick("appleAscAppId"),
    iosBuildNumber: pick("iosBuildNumber") || "1",
    androidVersionCode: pick("androidVersionCode") || "1",
    nativeLinkHosts,
    associatedUrls,
    androidHttpsAppLinks: linkOptIn === "true",
    universalLinkHost: pick("universalLinkHost"),
    universalLinkPathPrefix: pick("universalLinkPathPrefix"),
    legalBaseUrl,
    allowedEmails: pick("allowedEmails"),
    telemetryDsn: pick("telemetryDsn"),
    performanceToken: performance?.token ?? "",
    performanceHost: performance?.host ?? "",
    telemetryHost: pick("telemetryHost"),
    shareAnalytics: pick("shareAnalytics") || "false",
  };

  if (!resolved.iosBundleId) {
    fatal(
      "FATAL: no IOS_BUNDLE_ID set in either DEV or PROD profile.\n" +
        "Set DEV_IOS_BUNDLE_ID and/or PROD_IOS_BUNDLE_ID in mobile/.env.{dev,prod}.",
    );
  }
  if (!resolved.androidPackage) {
    fatal(
      "FATAL: no ANDROID_PACKAGE set in either DEV or PROD profile.\n" +
        "Set DEV_ANDROID_PACKAGE and/or PROD_ANDROID_PACKAGE in mobile/.env.{dev,prod}.",
    );
  }
  if (
    resolved.androidGoogleServicesFile &&
    options.validateAndroidGoogleServices
  ) {
    validateAndroidGoogleServicesFile(
      resolved.androidGoogleServicesFile,
      resolved.androidPackage,
    );
  }

  if (options.warnOnFrontendUrlFallback && !explicitFrontendUrl) {
    const activeFrontendVariable = `${appEnv.toUpperCase()}_FRONTEND_URL`;
    if (legalBaseUrl) {
      console.warn(
        `[load-env] WARNING: ${activeFrontendVariable} is not explicitly configured; ` +
          `using the resolved LEGAL_BASE_URL (${legalBaseUrl}) as the trusted QR-login ` +
          `frontend origin. Set ${activeFrontendVariable} explicitly so moving legal ` +
          "documents cannot break QR scanning.",
      );
    } else {
      console.warn(
        `[load-env] WARNING: NO TRUSTED FRONTEND URL RESOLVED FOR ${appEnv.toUpperCase()}. ` +
          `Web QR login scans will be rejected. Set ${activeFrontendVariable} explicitly.`,
      );
    }
  }

  return resolved;
}

function performanceDestination(host, token) {
  if (
    typeof token !== "string" ||
    !/^phc_[A-Za-z0-9_-]+$/.test(token) ||
    typeof host !== "string" ||
    !/^https:\/\/[^/?#@\\\s]+\/?$/i.test(host)
  ) return null;
  try {
    const url = new URL(host);
    return url.hostname && url.protocol === "https:"
      ? { host: url.origin, token }
      : null;
  } catch {
    return null;
  }
}

// Native launch listeners run before JS and must match the saved grant to this build.
function performanceLaunchBinding(profile) {
  const destination = performanceDestination(profile.performanceHost, profile.performanceToken);
  if (!destination) return "";
  return require("node:crypto").createHash("sha256")
    .update(JSON.stringify([destination.host, destination.token])).digest("hex");
}

function appIdentity(env) {
  return {
    name: env.APP_NAME || "NyxID Mobile",
    slug: env.APP_SLUG || "nyxid-mobile",
    scheme: env.APP_SCHEME || "nyxid",
    version: env.APP_VERSION || "1.0.4",
  };
}

module.exports = {
  loadEnv,
  resolveProfile,
  validateAndroidGoogleServicesFile,
  appIdentity,
  performanceDestination,
  performanceLaunchBinding,
  fatal,
  MOBILE_ROOT,
};
