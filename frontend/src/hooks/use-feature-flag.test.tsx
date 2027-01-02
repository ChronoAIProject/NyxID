import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { PropsWithChildren } from "react";
import { useFeature } from "./use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { useAuthStore } from "@/stores/auth-store";

const { mockGet } = vi.hoisted(() => ({ mockGet: vi.fn() }));

vi.mock("@/lib/api-client", () => ({
  api: { get: mockGet },
}));

function createWrapper() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return function Wrapper({ children }: PropsWithChildren) {
    return (
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    );
  };
}

function orgResponse(enabledFeatures: string[]) {
  return {
    id: "org-1",
    slug: "acme",
    display_name: "Acme",
    avatar_url: null,
    contact_email: null,
    created_at: "2026-01-01T00:00:00Z",
    remote_credential_integrity_verification_opt_out: false,
    your_role: "member",
    member_count: 1,
    enabled_features: enabledFeatures,
  };
}

beforeEach(() => {
  vi.clearAllMocks();
});

describe("useFeature", () => {
  it("is true when the org's enabled_features includes the flag", async () => {
    mockGet.mockResolvedValue(orgResponse([FEATURE_FLAG.AI_ASSISTANT]));
    const { result } = renderHook(
      () => useFeature(FEATURE_FLAG.AI_ASSISTANT, "org-1"),
      { wrapper: createWrapper() },
    );
    await waitFor(() => expect(result.current).toBe(true));
    expect(mockGet).toHaveBeenCalledWith("/orgs/org-1");
  });

  it("is false when the flag is absent from enabled_features", async () => {
    mockGet.mockResolvedValue(orgResponse([]));
    const { result } = renderHook(
      () => useFeature(FEATURE_FLAG.AI_ASSISTANT, "org-1"),
      { wrapper: createWrapper() },
    );
    // Let the query settle, then assert still-false (fail-closed).
    await waitFor(() => expect(mockGet).toHaveBeenCalled());
    expect(result.current).toBe(false);
  });

  it("fails closed to false while loading / without an orgId", () => {
    mockGet.mockResolvedValue(orgResponse([FEATURE_FLAG.AI_ASSISTANT]));
    const { result } = renderHook(
      () => useFeature(FEATURE_FLAG.AI_ASSISTANT, ""),
      { wrapper: createWrapper() },
    );
    expect(result.current).toBe(false);
    expect(mockGet).not.toHaveBeenCalled();
  });
});

describe("useFeature (personal / non-org context)", () => {
  afterEach(() => {
    useAuthStore.setState({ user: null });
  });

  it("reads capabilities.enabled_features from /users/me when no orgId", () => {
    useAuthStore.setState({
      user: {
        capabilities: { enabled_features: [FEATURE_FLAG.AI_ASSISTANT] },
      } as never,
    });
    const { result } = renderHook(() => useFeature(FEATURE_FLAG.AI_ASSISTANT), {
      wrapper: createWrapper(),
    });
    expect(result.current).toBe(true);
    expect(mockGet).not.toHaveBeenCalled(); // no org fetch in personal context
  });

  it("fails closed when the personal set lacks the flag", () => {
    useAuthStore.setState({
      user: { capabilities: { enabled_features: [] } } as never,
    });
    const { result } = renderHook(() => useFeature(FEATURE_FLAG.AI_ASSISTANT), {
      wrapper: createWrapper(),
    });
    expect(result.current).toBe(false);
  });
});

describe("feature flag catalog", () => {
  // The catalog keys are a wire contract with
  // `backend/src/services/feature_flag_service.rs::FEATURE_FLAGS`; a key that
  // drifts on one side silently disables the surface it gates instead of
  // failing. Pinning the literals makes a rename a deliberate two-sided edit.
  it("pins the backend registry key literals", () => {
    expect(FEATURE_FLAG).toEqual({
      OAUTH_REFRESH_CLIENT_AUTH: "auth:oauth-refresh-client-auth-v1",
      INVITATION_CODE: "auth:invitation-code",
      OAUTH_EXACT_REDIRECTS: "auth:oauth-exact-redirects-v1",
      APP_TOKEN_MANAGEMENT: "auth:app-token-management-v1",
      MOBILE_NEW_DOMAINS: "mobile:new-domains",
      MOBILE_MFA: "auth:mobile-mfa",
      STAGING_QR_LOGIN: "auth:staging-qr-login",
      AI_ASSISTANT: "experimental:ai-assistant",
      ASSISTANT_VOICE: "assistant:voice",
      VOICE_AGENT_KEY: "assistant:voice-agent-key",
      VOICE_OPENAI_PLATFORM: "assistant:voice-openai-platform",
      VOICE_GROK: "assistant:voice-grok",
      VOICE_GROK_PLATFORM: "assistant:voice-grok-platform",
      NYXAGENT_ENGINE: "assistant:nyxagent-engine",
      ASSISTANT_MODEL_CONTROLS: "assistant:model-controls",
      ASSISTANT_MODEL_POLICY: "assistant:model-policy",
      ASSISTANT_WORKSPACE_PREVIEW: "assistant:workspace-preview",
      ASSISTANT_CMA_SANDBOXES: "assistant:cma-sandboxes",
      ASSISTANT_OWNER_INVOCATIONS: "assistant:owner-invocations",
      MACHINE_CAPABILITIES: "assistant:machine-capabilities",
      SAVED_LOGIN_CREATIONS: "assistant:saved-login-creations",
      MACHINE_CONTEXTS: "assistant:machine-contexts",
      ORG_INSTRUCTION: "assistant:org-instruction-v1",
      ORG_SPECIALIST_CHANNELS: "nyxbot:org-specialist-channels",
      HOSTED_CONNECT_INTENT: "assistant:hosted-connect-intent-v1",
      AGENT_OPERATION_SCOPES: "assistant:operation-scopes",
      TURN_HANDOFF: "assistant:turn-handoff",
      GUEST_OPERATION_SCOPES: "assistant:guest-operation-scopes",
      CHANNEL_MEDIA: "assistant:channel-media",
      CHANNEL_GUEST_MEDIA: "assistant:channel-guest-media",
      GENERATED_ARTIFACTS: "assistant:generated-artifacts",
      ATTACHMENT_WRITES: "assistant:attachment-writes",
      AGENT_LEARNING: "assistant:agent-learning",
      SYSTEM_SKILLS: "assistant:system-skills",
      SKILL_PIN_DISABLE: "assistant:skill-pin-disable",
      SKILL_RUNS: "assistant:skill-runs",
      ORG_AGENTS: "assistant:org-agents",
      ORG_CREDIT_FUNDING: "experimental:org-credit-funding",
      SHARED_AGENTS: "assistant:shared-agents",
      ASSISTANT_NOTIFICATIONS: "assistant:notifications",
      ASSISTANT_GUILD: "assistant:guild",
      ASSISTANT_WORKSPACE_ORG_AGENTS: "assistant:workspace-org-agents",
      ASSISTANT_WORKSPACES: "assistant:workspaces",
      ASSISTANT_WORKSPACE_SETUP: "assistant:workspace-setup",
      ASSISTANT_WORKSPACE_TEMPLATES: "assistant:workspace-templates",
      ASSISTANT_WORKSPACE_CONTRACTS: "assistant:workspace-contracts",
      ASSISTANT_WORKSPACE_REQUESTS: "assistant:workspace-requests",
      ASSISTANT_WORKSPACE_CMA_AGENTS: "assistant:workspace-cma-agents",
      ASSISTANT_AVATARS: "assistant:avatars",
      OWN_MODEL_KEYS: "assistant:own-model-keys",
      INFERENCE_PLATFORM_MODELS: "inference:platform-models",
      BILLING: "experimental:billing",
      CLAIMS_REFILLS: "billing:claims-refills",
      CMA_SANDBOX_BILLING: "experimental:cma-sandbox-billing",
      CMA_SANDBOX_RATE_SYNC: "experimental:cma-sandbox-rate-sync",
      SERVICE_MONITORING: "services:monitoring",
      DIRECT_CHAT_ENGINE: "experimental:direct-chat-engine",
      MCP_PROGRAMS: "mcp:programs",
      NYXBOT_ADAPTERS: "nyxbot:service-adapters",
      NYXBOT_THREAD_FOLLOW: "nyxbot:thread-follow",
      NYXBOT_RELAY_RESPONSE_RECOVERY: "nyxbot:relay-response-recovery",
      DISCORD_GATEWAY: "channel:discord-gateway",
      EXECUTION_PERMISSIONS: "permissions:execution-v1",
      NYXBOT_GATEWAY_LARK: "nyxbot:gateway-lark",
      NYXBOT_GATEWAY_FEISHU: "nyxbot:gateway-feishu",
      NYXBOT_GATEWAY_DISCORD: "nyxbot:gateway-discord",
      NYXBOT_GATEWAY_SLACK: "nyxbot:gateway-slack",
      NYXBOT_GATEWAY_WHATSAPP: "nyxbot:gateway-whatsapp",
      NYXBOT_GATEWAY_X: "nyxbot:gateway-x",
      NYXBOT_GATEWAY_AURINKO: "nyxbot:gateway-aurinko",
    });
  });
});
