import { createHash, randomBytes } from "node:crypto";

import type { NyxIdApiError, NyxIdPluginConfig, TokenProfile, ToolContext } from "./types.js";

const DEFAULT_SCOPE = "openid profile email";
const DEFAULT_DELEGATION_SCOPE = "proxy:*";
const DEFAULT_BASE_URL = "https://api.nyxid.ai";
const EXPIRY_SKEW_SECONDS = 30;

export function normalizeBaseUrl(input: string): string {
  let end = input.length;
  while (end > 0 && input.charCodeAt(end - 1) === 47) end--;
  return end === input.length ? input : input.slice(0, end);
}

export function normalizeConfig(input: Partial<NyxIdPluginConfig> | undefined): NyxIdPluginConfig {
  return {
    baseUrl: normalizeBaseUrl(input?.baseUrl?.trim() || process.env.NYXID_BASE_URL?.trim() || DEFAULT_BASE_URL),
    clientId: input?.clientId?.trim() || undefined,
    clientSecret: input?.clientSecret?.trim() || undefined,
    defaultScopes: input?.defaultScopes?.trim() || DEFAULT_SCOPE,
    delegationScopes: input?.delegationScopes?.trim() || DEFAULT_DELEGATION_SCOPE,
    apiKey: input?.apiKey?.trim() || undefined,
  };
}

export function requireOAuthClient(config: NyxIdPluginConfig): asserts config is NyxIdPluginConfig & { clientId: string } {
  if (!config.clientId) {
    throw new Error("NyxID OAuth login requires clientId.");
  }
}

export function createPkcePair(): { verifier: string; challenge: string } {
  const verifier = randomBytes(32).toString("base64url");
  const challenge = createHash("sha256").update(verifier).digest("base64url");
  return { verifier, challenge };
}

export function createOpaqueState(): string {
  return randomBytes(16).toString("hex");
}

export function buildAuthorizeUrl(
  config: NyxIdPluginConfig,
  input: { redirectUri: string; state: string; challenge: string; scope?: string },
  frontendUrl: string = config.baseUrl,
): string {
  requireOAuthClient(config);

  const url = new URL("/oauth/authorize", frontendUrl);
  if (url.protocol !== "https:" && !(url.protocol === "http:" && new URL(config.baseUrl).protocol === "http:")) {
    throw new Error("Invalid NyxID browser origin.");
  }
  url.searchParams.set("response_type", "code");
  url.searchParams.set("client_id", config.clientId);
  url.searchParams.set("redirect_uri", input.redirectUri);
  url.searchParams.set("scope", input.scope?.trim() || config.defaultScopes || DEFAULT_SCOPE);
  url.searchParams.set("state", input.state);
  url.searchParams.set("code_challenge", input.challenge);
  url.searchParams.set("code_challenge_method", "S256");
  return url.toString();
}

export function buildProxyUrl(baseUrl: string, service: string, apiPath: string): string {
  const trimmedPath = apiPath.replace(/^\/+/, "");
  return `${normalizeBaseUrl(baseUrl)}/api/v1/proxy/s/${encodeURIComponent(service)}/${trimmedPath}`;
}

export function decodeJwtPayload(token: string): Record<string, unknown> | null {
  const parts = token.split(".");
  if (parts.length < 2) {
    return null;
  }

  try {
    const payload = Buffer.from(parts[1], "base64url").toString("utf8");
    return JSON.parse(payload) as Record<string, unknown>;
  } catch {
    return null;
  }
}

export function isTokenFresh(token: string | undefined, expiresAt: number | undefined): boolean {
  if (!token) {
    return false;
  }

  if (typeof expiresAt === "number") {
    return expiresAt > nowEpochSeconds() + EXPIRY_SKEW_SECONDS;
  }

  const payload = decodeJwtPayload(token);
  if (!payload || typeof payload.exp !== "number") {
    return true;
  }

  return payload.exp > nowEpochSeconds() + EXPIRY_SKEW_SECONDS;
}

export function computeExpiryTimestamp(expiresInSeconds: number): number {
  return nowEpochSeconds() + expiresInSeconds;
}

export function nowEpochSeconds(): number {
  return Math.floor(Date.now() / 1000);
}

export function mapNyxIdError(error: NyxIdApiError): string {
  switch (error.error_code) {
    case 1000:
      return `NyxID rejected the request: ${error.message}`;
    case 1001:
      return "NyxID authentication failed. Reconnect the NyxID account, replace the API key, or refresh the token.";
    case 1002:
      return `NyxID denied the request: ${error.message}`;
    case 3000:
      return "NyxID rejected the PKCE verifier for this OAuth flow.";
    case 3001:
      return "NyxID rejected the redirect URI configured for this OpenClaw plugin.";
    case 3002:
      return `NyxID rejected the requested scope: ${error.message}`;
    case 7000:
      return "NyxID requires user approval before this action can continue.";
    case 8003:
      return "NyxID could not complete the node-backed proxy request.";
    default:
      return error.message || "NyxID returned an unknown error.";
  }
}

export function asNyxIdError(value: unknown): NyxIdApiError | null {
  if (!value || typeof value !== "object") {
    return null;
  }

  const candidate = value as Partial<NyxIdApiError>;
  if (
    typeof candidate.error === "string" &&
    typeof candidate.error_code === "number" &&
    typeof candidate.message === "string"
  ) {
    return candidate as NyxIdApiError;
  }

  return null;
}

export async function loadProfile(
  context: ToolContext,
  config?: NyxIdPluginConfig,
): Promise<TokenProfile> {
  const profileFromAuth = context.auth?.profile;
  if (profileFromAuth) {
    return profileFromAuth;
  }

  const fromContext = await context.getProviderProfile?.("nyxid");
  if (fromContext) {
    return fromContext;
  }

  const fromAuthGetter = await context.auth?.getProviderProfile?.("nyxid");
  if (fromAuthGetter) {
    return fromAuthGetter;
  }

  const envAccessToken = context.env?.NYXID_ACCESS_TOKEN;
  if (envAccessToken) {
    return { accessToken: envAccessToken, tokenType: "Bearer" };
  }

  const envApiKey = context.env?.NYXID_API_KEY ?? config?.apiKey;
  if (envApiKey) {
    return { apiKey: envApiKey };
  }

  throw new Error("No NyxID auth profile is available. Connect NyxID with OAuth or provide NYXID_API_KEY.");
}

export async function saveProfile(context: ToolContext, profile: TokenProfile): Promise<void> {
  await context.saveProviderProfile?.("nyxid", profile);
  await context.auth?.saveProfile?.(profile);
  if (context.auth?.profile) {
    context.auth.profile = profile;
  }
}
