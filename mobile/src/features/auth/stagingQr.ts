import { Platform } from "react-native";
import { z } from "zod";
import { mobileApi } from "../../lib/api/mobileApi";
import { getApiBaseUrl } from "../../lib/api/baseUrl";
import { authSessionGeneration } from "../../lib/auth/sessionStore";
import { formatAuthDeviceUserCode, normalizeAuthDeviceUserCode } from "./deviceUserCode";
import type { StagingLoginKind } from "../../lib/api/stagingPublicPreviewApi";

export const CHRONOAI_ORG_ID = "52aa284c-b5b2-49bd-9d12-79f24772dbd7";
export type StagingQrEligibility = "eligible" | "ineligible" | "unavailable";

export async function checkStagingQrEligibility(): Promise<StagingQrEligibility> {
  if (Platform.OS !== "ios") return "ineligible";
  const generation = authSessionGeneration();
  try {
    const origin = new URL(getApiBaseUrl()).origin;
    if (!["https://nyxid.ai", "https://api.nyxid.ai", "https://nyx-api.chrono-ai.fun"].includes(origin)) return "ineligible";
    const profile = await mobileApi.getAccountProfile();
    if (generation !== authSessionGeneration()) return "unavailable";
    if (!profile.is_active || !profile.email_verified || !profile.id ||
      ("user_type" in profile && profile.user_type !== "person") ||
      !profile.capabilities?.enabled_features?.includes("auth:staging-qr-login")) return "ineligible";
    const result = z.object({ orgs: z.array(z.object({ id: z.string() })) })
      .parse(await mobileApi.getOrganizations(profile.id));
    if (generation !== authSessionGeneration()) return "unavailable";
    return result.orgs.some((org) => org.id === CHRONOAI_ORG_ID) ? "eligible" : "ineligible";
  } catch { return "unavailable"; }
}

export function stagingApprovalUrl(code: string, kind: StagingLoginKind) {
  const normalized = normalizeAuthDeviceUserCode(code);
  if (!normalized || !["device", "agent-key"].includes(kind)) throw new Error("invalid_staging_request");
  return `https://staging.nyxid.ai/login/${kind}?user_code=${encodeURIComponent(formatAuthDeviceUserCode(normalized))}`;
}

let browser: typeof import("expo-web-browser") | undefined;
let browserOwner: symbol | null = null;
export async function openStagingBrowser(code: string, kind: StagingLoginKind, guard: () => void) {
  if (browserOwner) throw new Error("staging_browser_busy");
  const owner = Symbol("staging-browser"); browserOwner = owner;
  try {
    if (await checkStagingQrEligibility() !== "eligible") throw new Error("staging_access_unavailable");
    guard();
    browser = await import("expo-web-browser");
    guard();
    if (browserOwner !== owner) throw new Error("staging_browser_cancelled");
    await browser.openAuthSessionAsync(stagingApprovalUrl(code, kind), null, { preferEphemeralSession: true });
    guard();
  } finally { if (browserOwner === owner) browserOwner = null; }
}
export function dismissStagingBrowser() {
  if (!browserOwner) return;
  browserOwner = null;
  try { browser?.dismissAuthSession(); } catch { /* The system may already have closed it. */ }
}
