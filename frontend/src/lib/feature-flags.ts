import type { User } from "@/types/api";

/**
 * Feature flag catalog — the single client-side source of truth for flag keys.
 *
 * Mirrors the backend registry
 * (`backend/src/services/feature_flag_service.rs::FEATURE_FLAGS`); keys MUST
 * match the backend exactly. The backend owns authoritative metadata and
 * resolution — the client only needs the typed keys to gate UI.
 *
 * Reference flags by their catalog constant:
 *
 *   import { FEATURE_FLAG } from "@/lib/feature-flags";
 *   const on = useFeature(FEATURE_FLAG.AI_ASSISTANT, orgId);
 *
 * Adding a flag: add the key to the backend registry (deploy), then add one
 * entry here. `FeatureFlag` then narrows from `string` to the exact union, so
 * every call site becomes compile-time checked.
 */
export const FEATURE_FLAG = {
  // Off permits mobile social first-factor holders to sign in without MFA.
  MOBILE_MFA: "auth:mobile-mfa",
  OAUTH_REFRESH_CLIENT_AUTH: "auth:oauth-refresh-client-auth-v1",
  STAGING_QR_LOGIN: "auth:staging-qr-login",
  INVITATION_CODE: "auth:invitation-code",
  OAUTH_EXACT_REDIRECTS: "auth:oauth-exact-redirects-v1",
  APP_TOKEN_MANAGEMENT: "auth:app-token-management-v1",
  // Global only: mobile builds with both domain sets read it at launch.
  MOBILE_NEW_DOMAINS: "mobile:new-domains",
  AI_ASSISTANT: "experimental:ai-assistant",
  BILLING: "experimental:billing",
  CLAIMS_REFILLS: "billing:claims-refills",
  ORG_CREDIT_FUNDING: "experimental:org-credit-funding",
  CMA_SANDBOX_BILLING: "experimental:cma-sandbox-billing",
  CMA_SANDBOX_RATE_SYNC: "experimental:cma-sandbox-rate-sync",
  OWN_MODEL_KEYS: "assistant:own-model-keys",
  INFERENCE_PLATFORM_MODELS: "inference:platform-models",
  SERVICE_MONITORING: "services:monitoring",
  DIRECT_CHAT_ENGINE: "experimental:direct-chat-engine",
  MCP_PROGRAMS: "mcp:programs",
  ASSISTANT_VOICE: "assistant:voice",
  VOICE_AGENT_KEY: "assistant:voice-agent-key",
  VOICE_GROK: "assistant:voice-grok",
  VOICE_GROK_PLATFORM: "assistant:voice-grok-platform",
  VOICE_OPENAI_PLATFORM: "assistant:voice-openai-platform",
  ASSISTANT_OWNER_INVOCATIONS: "assistant:owner-invocations",
  NYXAGENT_ENGINE: "assistant:nyxagent-engine",
  ASSISTANT_MODEL_POLICY: "assistant:model-policy",
  ASSISTANT_MODEL_CONTROLS: "assistant:model-controls",
  ASSISTANT_WORKSPACE_PREVIEW: "assistant:workspace-preview",
  ASSISTANT_CMA_SANDBOXES: "assistant:cma-sandboxes",
  ORG_SPECIALIST_CHANNELS: "nyxbot:org-specialist-channels",
  ORG_AGENTS: "assistant:org-agents",
  SHARED_AGENTS: "assistant:shared-agents",
  // Default off: the Notifications bell, feed, sidebar unread markers and push switches.
  ASSISTANT_NOTIFICATIONS: "assistant:notifications",
  ASSISTANT_GUILD: "assistant:guild",
  ASSISTANT_WORKSPACE_ORG_AGENTS: "assistant:workspace-org-agents",
  ASSISTANT_WORKSPACES: "assistant:workspaces",
  ASSISTANT_WORKSPACE_SETUP: "assistant:workspace-setup",
  ASSISTANT_WORKSPACE_TEMPLATES: "assistant:workspace-templates",
  ASSISTANT_WORKSPACE_CONTRACTS: "assistant:workspace-contracts",
  ASSISTANT_WORKSPACE_REQUESTS: "assistant:workspace-requests",
  ASSISTANT_WORKSPACE_CMA_AGENTS: "assistant:workspace-cma-agents",
  // Default off: personalised blob avatars, moods and the avatar editor.
  ASSISTANT_AVATARS: "assistant:avatars",
  MACHINE_CAPABILITIES: "assistant:machine-capabilities",
  SAVED_LOGIN_CREATIONS: "assistant:saved-login-creations",
  ORG_INSTRUCTION: "assistant:org-instruction-v1",
  EXECUTION_PERMISSIONS: "permissions:execution-v1",
  HOSTED_CONNECT_INTENT: "assistant:hosted-connect-intent-v1",
  MACHINE_CONTEXTS: "assistant:machine-contexts",
  AGENT_OPERATION_SCOPES: "assistant:operation-scopes",
  TURN_HANDOFF: "assistant:turn-handoff",
  GENERATED_ARTIFACTS: "assistant:generated-artifacts",
  GUEST_OPERATION_SCOPES: "assistant:guest-operation-scopes",
  CHANNEL_MEDIA: "assistant:channel-media",
  CHANNEL_GUEST_MEDIA: "assistant:channel-guest-media",
  ATTACHMENT_WRITES: "assistant:attachment-writes",
  AGENT_LEARNING: "assistant:agent-learning",
  SYSTEM_SKILLS: "assistant:system-skills",
  SKILL_PIN_DISABLE: "assistant:skill-pin-disable",
  // NYX skill template outlines; off by default, piloted per person.
  SKILL_RUNS: "assistant:skill-runs",
  NYXBOT_ADAPTERS: "nyxbot:service-adapters",
  NYXBOT_THREAD_FOLLOW: "nyxbot:thread-follow",
  NYXBOT_RELAY_RESPONSE_RECOVERY: "nyxbot:relay-response-recovery",
  DISCORD_GATEWAY: "channel:discord-gateway",
  NYXBOT_GATEWAY_LARK: "nyxbot:gateway-lark",
  NYXBOT_GATEWAY_FEISHU: "nyxbot:gateway-feishu",
  NYXBOT_GATEWAY_DISCORD: "nyxbot:gateway-discord",
  NYXBOT_GATEWAY_SLACK: "nyxbot:gateway-slack",
  NYXBOT_GATEWAY_WHATSAPP: "nyxbot:gateway-whatsapp",
  NYXBOT_GATEWAY_X: "nyxbot:gateway-x",
  NYXBOT_GATEWAY_AURINKO: "nyxbot:gateway-aurinko",
} as const;

type FeatureFlagKey = (typeof FEATURE_FLAG)[keyof typeof FEATURE_FLAG];

/**
 * Union of every known flag key. While the catalog is empty this is `string`
 * (nothing to constrain); it narrows to the exact union as flags are added.
 */
export type FeatureFlag = [FeatureFlagKey] extends [never]
  ? string
  : FeatureFlagKey;

export function userHasFeature(
  user: Pick<User, "capabilities"> | null | undefined,
  flag: FeatureFlag,
): boolean {
  return user?.capabilities?.enabled_features?.includes(flag) ?? false;
}

/** Resolved without a user or organization; only a global override applies. */
const GLOBAL_ONLY_FLAGS: readonly string[] = [
  FEATURE_FLAG.OAUTH_REFRESH_CLIENT_AUTH,
  FEATURE_FLAG.INVITATION_CODE,
  FEATURE_FLAG.OAUTH_EXACT_REDIRECTS,
  FEATURE_FLAG.APP_TOKEN_MANAGEMENT,
  FEATURE_FLAG.MOBILE_NEW_DOMAINS,
  FEATURE_FLAG.CMA_SANDBOX_RATE_SYNC,
  FEATURE_FLAG.CLAIMS_REFILLS,
];

export function isGlobalOnlyFlag(key: string): boolean {
  return GLOBAL_ONLY_FLAGS.includes(key);
}

/** Enabled per person only; the backend refuses global and organization enables. */
const USER_ONLY_FLAGS: readonly string[] = [FEATURE_FLAG.EXECUTION_PERMISSIONS];

export function isUserOnlyFlag(key: string): boolean {
  return USER_ONLY_FLAGS.includes(key);
}

/** All flag keys as an array (iteration, validation, tests). */
export const FEATURE_FLAG_KEYS = Object.values(FEATURE_FLAG) as FeatureFlag[];

/** Type guard: is this arbitrary string a known feature-flag key? */
export function isKnownFeatureFlag(key: string): key is FeatureFlag {
  return (FEATURE_FLAG_KEYS as readonly string[]).includes(key);
}
