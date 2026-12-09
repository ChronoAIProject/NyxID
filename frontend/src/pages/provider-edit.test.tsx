vi.mock("@/components/providers/provider-services", () => ({
  ProviderServices: () => <div>Linked service configuration</div>,
}));
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "@/lib/api-client";
import { useAuthStore } from "@/stores/auth-store";
import type { ProviderConfig } from "@/types/api";
import { ProviderEditPage } from "./provider-edit";

vi.mock("@tanstack/react-router", () => ({
  useNavigate: () => vi.fn(),
  useParams: () => ({ providerId: "twitter-provider" }),
}));

vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }));

const provider: ProviderConfig = {
  id: "twitter-provider",
  slug: "twitter",
  name: "Twitter / X",
  description: null,
  provider_type: "oauth2",
  has_oauth_config: true,
  authorization_url: "https://twitter.com/i/oauth2/authorize",
  token_url: "https://api.twitter.com/2/oauth2/token",
  has_client_id: true,
  has_client_secret: true,
  credential_mode: "both",
  default_scopes: ["tweet.read", "tweet.write", "users.read"],
  supports_pkce: true,
  device_code_url: null,
  device_token_url: null,
  device_verification_url: null,
  hosted_callback_url: null,
  api_key_instructions: null,
  api_key_url: null,
  token_endpoint_auth_method: "client_secret_basic",
  extra_auth_params: null,
  device_code_format: "rfc8628",
  client_id_param_name: null,
  requires_gateway_url: false,
  icon_url: null,
  documentation_url: null,
  is_active: true,
  created_at: "2026-09-01T00:00:00Z",
  updated_at: "2026-09-01T00:00:00Z",
};

function renderEditor(
  credentialMode: ProviderConfig["credential_mode"] = "both",
  authorizationNonceRequired?: boolean,
  clientAuth: string = "client_secret_basic",
  hasClient = true,
  oauthResource?: string,
) {
  vi.spyOn(api, "get").mockResolvedValue({
    ...provider,
    credential_mode: credentialMode,
    oauth_resource: oauthResource,
    authorization_nonce_required: authorizationNonceRequired,
    token_endpoint_auth_method: clientAuth,
    has_client_id: hasClient,
    has_client_secret: hasClient && clientAuth !== "none" && clientAuth !== "private_key_jwt",
  });
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return render(
    <QueryClientProvider client={client}>
      <ProviderEditPage />
    </QueryClientProvider>,
  );
}

describe("ProviderEditPage", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    useAuthStore.setState({ user: null });
  });

  function signInAdmin() {
    useAuthStore.setState({ user: {
      id: "admin", email: "admin@example.com", display_name: null,
      avatar_url: null, email_verified: true, mfa_enabled: false,
      is_admin: true, is_active: true, created_at: "2026-09-01T00:00:00Z",
    } });
  }

  it("reviews resource clearing and sends null without touching credentials", async () => {
    signInAdmin();
    const put = vi.spyOn(api, "put").mockResolvedValue(provider);
    const user = userEvent.setup();
    renderEditor("both", false, "client_secret_basic", true, "https://example.com/mcp");
    const resource = await screen.findByLabelText("OAuth resource URL");
    await user.clear(resource);
    await user.click(screen.getByRole("button", { name: "Save Changes" }));
    expect(put).not.toHaveBeenCalled();
    await user.click(await screen.findByRole("button", { name: "Confirm changes" }));
    await waitFor(() => expect(put).toHaveBeenCalledWith("/providers/twitter-provider", { oauth_resource: null }));
  });

  it("reviews an Admin's explicit client clear without sending typed credentials", async () => {
    signInAdmin();
    const put = vi.spyOn(api, "put").mockResolvedValue(provider);
    const user = userEvent.setup();
    renderEditor();
    await user.type(await screen.findByLabelText(/^Client ID/), "unsaved-id");
    await user.click(screen.getByRole("button", { name: "Clear OAuth client" }));
    expect(put).not.toHaveBeenCalled();
    expect(screen.getByRole("dialog", { name: "Review changes" })).toHaveTextContent("Connections may stop refreshing");
    await user.click(screen.getByRole("button", { name: "Confirm changes" }));
    await waitFor(() => expect(put).toHaveBeenCalledWith("/providers/twitter-provider", {
      clear_client_credentials: true,
    }));
  });

  it("clears an unsaved secret when an Admin selects a public PKCE client", async () => {
    signInAdmin();
    const put = vi.spyOn(api, "put").mockResolvedValue(provider);
    const user = userEvent.setup();
    renderEditor("admin", undefined, "client_secret_basic", false);
    await user.type(await screen.findByLabelText(/^Client Secret/), "discard-this-secret");
    await user.click(screen.getByLabelText("Token endpoint authentication:"));
    await user.click(screen.getByRole("option", { name: "Public client (PKCE, no secret)" }));
    expect(screen.queryByLabelText(/^Client Secret/)).not.toBeInTheDocument();
    await user.type(screen.getByLabelText(/^Client ID/), "public-id");
    await user.click(screen.getByRole("button", { name: "Save Changes" }));
    await user.click(await screen.findByRole("button", { name: "Confirm changes" }));
    await waitFor(() => expect(put).toHaveBeenCalledWith("/providers/twitter-provider", {
      client_id: "public-id", token_endpoint_auth_method: "none",
    }));
  });

  it("reviews switching an existing public client from Admin Only to Admin or User without replacing credentials", async () => {
    signInAdmin();
    const put = vi.spyOn(api, "put").mockResolvedValue({ ...provider, token_endpoint_auth_method: "none", has_client_secret: false });
    const user = userEvent.setup();
    renderEditor("admin", undefined, "none");
    await user.click(await screen.findByLabelText("Credential Mode"));
    await user.click(screen.getByRole("option", { name: "Admin or User" }));
    await user.click(screen.getByRole("button", { name: "Save Changes" }));
    expect(put).not.toHaveBeenCalled();
    await user.click(await screen.findByRole("button", { name: "Confirm changes" }));
    await waitFor(() => expect(put).toHaveBeenCalledWith("/providers/twitter-provider", { credential_mode: "both" }));
    expect(screen.queryByLabelText(/^Client Secret/)).not.toBeInTheDocument();
  });

  it("saves only the client ID for a managed public PKCE app", async () => {
    const put = vi.spyOn(api, "put").mockResolvedValue(provider);
    const user = userEvent.setup();
    renderEditor("admin", undefined, "none");
    const clientId = await screen.findByLabelText(/^Client ID/);
    expect(screen.queryByLabelText(/^Client Secret/)).not.toBeInTheDocument();
    await user.type(clientId, "public-client-id");
    await user.click(screen.getByRole("button", { name: "Save Changes" }));
    await user.click(await screen.findByRole("button", { name: "Confirm changes" }));
    await waitFor(() => expect(put).toHaveBeenCalledWith("/providers/twitter-provider", {
      client_id: "public-client-id",
    }));
  });

  it("submits OAuth app credentials without retyping the configured URLs", async () => {
    const put = vi.spyOn(api, "put").mockResolvedValue(provider);
    const user = userEvent.setup();
    renderEditor();

    const clientId = await screen.findByLabelText(/^Client ID/);
    const save = screen.getByRole("button", { name: "Save Changes" });
    expect(save).toBeDisabled();
    await user.type(clientId, "test-client-id");
    await user.type(
      screen.getByLabelText(/^Client Secret/),
      "test-client-secret",
    );
    expect(save).toBeEnabled();
    await user.click(save);
    const review = await screen.findByRole("dialog", {
      name: "Review changes",
    });
    expect(put).not.toHaveBeenCalled();
    expect(review).not.toHaveTextContent("test-client-id");
    expect(review).not.toHaveTextContent("test-client-secret");
    await user.click(screen.getByRole("button", { name: "Confirm changes" }));

    await waitFor(() => expect(put).toHaveBeenCalledOnce());
    expect(put).toHaveBeenCalledWith("/providers/twitter-provider", {
      client_id: "test-client-id",
      client_secret: "test-client-secret",
    });
    const body = put.mock.calls[0]?.[1] as Record<string, unknown>;
    for (const field of ["authorization_url", "token_url", "revocation_url"]) {
      expect(body).not.toHaveProperty(field);
    }
  });

  it.each(["metadata", "disable"] as const)(
    "saves managed signing provider %s without submitting its authentication method",
    async (edit) => {
      signInAdmin();
      const put = vi.spyOn(api, "put").mockResolvedValue(provider);
      const user = userEvent.setup();
      renderEditor("admin", undefined, "private_key_jwt");
      const name = await screen.findByLabelText("Name");
      expect(screen.queryByLabelText("Token endpoint authentication:")).not.toBeInTheDocument();
      if (edit === "metadata") {
        await user.clear(name);
        await user.type(name, "Managed APEX metadata");
      } else {
        await user.click(screen.getByRole("switch", { name: "Active" }));
      }
      await user.click(screen.getByRole("button", { name: "Save Changes" }));
      await user.click(await screen.findByRole("button", { name: "Confirm changes" }));
      await waitFor(() => expect(put).toHaveBeenCalledWith("/providers/twitter-provider",
        edit === "metadata" ? { name: "Managed APEX metadata" } : { is_active: false },
      ));
      expect(put.mock.calls[0]?.[1]).not.toHaveProperty("token_endpoint_auth_method");
    },
  );

  it("preserves enabled nonce when changing only the provider name", async () => {
    const put = vi.spyOn(api, "put").mockResolvedValue({ ...provider, authorization_nonce_required: true });
    const user = userEvent.setup();
    renderEditor("both", true);
    const name = await screen.findByLabelText("Name");
    await user.clear(name);
    await user.type(name, "Updated provider");
    await user.click(screen.getByRole("button", { name: "Save Changes" }));
    await user.click(await screen.findByRole("button", { name: "Confirm changes" }));
    await waitFor(() => expect(put).toHaveBeenCalledWith("/providers/twitter-provider", { name: "Updated provider" }));
    expect(screen.getByRole("switch", { name: "Authorization nonce required" })).toBeChecked();
  });

  it.each([undefined, false, true])(
    "edits the hosted authorization nonce from %s and submits only that setting",
    async (enabled) => {
      const put = vi.spyOn(api, "put").mockResolvedValue(provider);
      const user = userEvent.setup();
      renderEditor("both", enabled);
      const toggle = await screen.findByRole("switch", { name: "Authorization nonce required" });
      expect(toggle).toHaveAttribute("aria-checked", String(enabled ?? false));
      const save = screen.getByRole("button", { name: "Save Changes" });
      expect(save).toBeDisabled();
      await user.click(toggle);
      expect(save).toBeEnabled();
      await user.click(save);
      await user.click(await screen.findByRole("button", { name: "Confirm changes" }));
      await waitFor(() => expect(put).toHaveBeenCalledWith("/providers/twitter-provider", {
        authorization_nonce_required: !(enabled ?? false),
      }));
    },
  );

  it.each([
    ["user", "User Provided"],
    ["both", "Admin or User"],
  ] as const)(
    "shows the fetched %s credential mode in the trigger",
    async (mode, label) => {
      renderEditor(mode);
      const trigger = await screen.findByRole("combobox", {
        name: "Credential Mode",
      });
      await waitFor(() => expect(trigger).toHaveTextContent(label));
    },
  );
});
