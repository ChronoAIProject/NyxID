import { hasImageGrant, imageScopes, needsImageConsent } from "@/lib/image-consent";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { CredentialBindingChoice } from "@/components/shared/credential-binding-choice";
import {
  composeTokenExchangeCredential,
  parseTokenExchangeCredential,
} from "@/lib/token-exchange-credential";
import { OAuthClientSourceChoice } from "@/components/shared/oauth-client-source-choice";
import { NyxidIcon } from "@/components/brand/nyxid-icon";
import { useState, useEffect, useRef, useCallback, useMemo } from "react";
import {
  KEY_AUTH_ACTIVE,
  KEY_AUTH_FAILED,
  useCatalog,
  useCreateKey,
  useUpdateKey,
  useKeyAuthorizationStatus,
} from "@/hooks/use-keys";
import { useNodes } from "@/hooks/use-nodes";
import { useOrgs } from "@/hooks/use-orgs";
import {
  useInitiateOAuth,
  useInitiateDeviceCode,
  usePollDeviceCode,
} from "@/hooks/use-providers";
import { ApiError, api } from "@/lib/api-client";
import { UpstreamScopePicker } from "@/components/shared/upstream-scope-picker";
import { includeRequiredScopes, includesScope } from "@/lib/parse-additional-scopes";
import { copyToClipboard } from "@/lib/utils";
import { Button, ButtonIcon } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { OrgScopeSelect } from "@/components/shared/org-scope-select";
import { OAuthCallbackGuidance } from "@/components/shared/twitter-oauth-guidance";
import { Dialog, DialogContent, DialogFooter } from "@/components/ui/dialog";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Badge } from "@/components/ui/badge";
import { Skeleton } from "@/components/ui/skeleton";
import {
  ArrowLeft,
  Building2,
  ExternalLink,
  Globe,
  Search,
  Loader2,
  Copy,
  CheckCircle2,
  AlertCircle,
  Server,
  Terminal,
} from "lucide-react";
import { toast } from "sonner";
import { ServiceIcon } from "@/components/service-icon";
import { StepHeader } from "@/components/dashboard/step-header";
import {
  ConnectVerifyStep,
  type CreatedKey,
} from "@/components/dashboard/connect-verify-step";
import type { CatalogEntry, KeyInfo } from "@/types/keys";
import type { DeviceCodePollResponse } from "@/types/api";
import { isValidHttpUrl } from "@/schemas/http-url";
import { openOAuthPopup, type OAuthPopupHandle } from "@/lib/oauth-popup";
import {
  oauthAttemptNonceSchema,
  validateAuthorizationUrl,
  validateHttpAuthorizationUrl,
} from "@/schemas/oauth-popup";
import { useOAuthPopupStore } from "@/stores/oauth-popup-store";
import { useOAuthPopupReceiver } from "@/hooks/use-oauth-popup";
import type { OAuthFlowKind } from "@/types/oauth-popup";

const POPUP_CLOSED_POLL_MS = 1_000;

function postHogRegion(entry: CatalogEntry): "US" | "EU" | null {
  if (entry.provider_type !== "oauth2" || !/^PostHog(?:\s|$)/i.test(entry.name)) {
    return null;
  }
  try {
    const url = new URL(entry.base_url);
    if (url.protocol !== "https:" || url.port || url.username || url.password) {
      return null;
    }
    if (url.hostname === "us.posthog.com") return "US";
    if (url.hostname === "eu.posthog.com") return "EU";
  } catch {
    return null;
  }
  return null;
}

type WizardStep =
  | "binding"
  | "catalog"
  | "routing"
  | "form"
  | "node_setup"
  | "oauth_credentials"
  | "oauth"
  | "device_code"
  /**
   * Aha-moment step (wave-aha-1 A4): after POST /keys succeeds, the dialog
   * stays open on this step and fires a single real broker call against
   * the new service so the user sees their first 200 INSIDE the dialog
   * instead of having to navigate to /keys/{id} → API Usage → Verify.
   */
  | "verify";

/**
 * Pick the completion mode for a synchronous form-submit (the
 * createKey.onSuccess handlers). `auth_method=none` services like
 * `llm-openai-codex` get "none" so the verify step skips the probe;
 * everything else is "credential" because the user typed a secret.
 *
 * OAuth + device_code completions don't go through this helper — they
 * land in `handleAuthComplete` which sets the mode based on the wizard
 * `step` directly (since the step type already encodes which flavor
 * fired the completion).
 */
function pickCompletionMode(
  selectedEntry: CatalogEntry | null,
  formAuthMethod: string,
): "credential" | "none" {
  const effective = selectedEntry
    ? (selectedEntry.auth_method ?? "bearer")
    : formAuthMethod;
  return effective === "none" ? "none" : "credential";
}

interface FormState {
  readonly credential: string;
  readonly label: string;
  readonly endpointUrl: string;
  readonly slug: string;
  readonly authMethod: string;
  readonly authKeyName: string;
  readonly nodeId: string;
  readonly serviceType: string;
  readonly sshHost: string;
  readonly sshPort: string;
  readonly sshCertificateAuth: boolean;
  readonly sshPrincipals: string;
  readonly sshCertificateTtlMinutes: string;
  readonly adminOnly: boolean;
  /** Optional OpenAPI spec URL — enables endpoint discovery for AI tools. */
  readonly openapiSpecUrl: string;
}

const AUTH_METHOD_DEFAULTS: Record<string, string> = {
  bearer: "Authorization",
  header: "X-API-Key",
  query: "key",
  path: "bot",
  basic: "Authorization",
  oidc: "Authorization",
  oauth2: "Authorization",
  body: "app_secret",
  bot_bearer: "Authorization",
  token_exchange: "",
  aws_sigv4: "",
  ifttt_webhook: "",
  ifttt_mcp: "Authorization",
  none: "",
};

// AWS SigV4 credential is a JSON object with these fields, stored on
// the backend as the encrypted `credential` blob. `session_token` is
// optional for callers using STS temporary credentials (Codex review
// REC 9). Default region+service cover the AWS Cost Explorer common
// case; users with other AWS services can override.
interface AwsSigv4Fields {
  readonly access_key_id: string;
  readonly secret_access_key: string;
  readonly region: string;
  readonly service: string;
  readonly session_token: string;
}

const AWS_SIGV4_DEFAULTS: AwsSigv4Fields = {
  access_key_id: "",
  secret_access_key: "",
  region: "us-east-1",
  service: "ce",
  session_token: "",
};

function parseAwsSigv4Credential(credential: string): AwsSigv4Fields {
  if (!credential) return AWS_SIGV4_DEFAULTS;
  try {
    const parsed = JSON.parse(credential);
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      return {
        access_key_id:
          typeof parsed.access_key_id === "string" ? parsed.access_key_id : "",
        secret_access_key:
          typeof parsed.secret_access_key === "string"
            ? parsed.secret_access_key
            : "",
        region:
          typeof parsed.region === "string"
            ? parsed.region
            : AWS_SIGV4_DEFAULTS.region,
        service:
          typeof parsed.service === "string"
            ? parsed.service
            : AWS_SIGV4_DEFAULTS.service,
        session_token:
          typeof parsed.session_token === "string" ? parsed.session_token : "",
      };
    }
  } catch {
    // Fall through to defaults on parse error.
  }
  return AWS_SIGV4_DEFAULTS;
}

function composeAwsSigv4Credential(fields: AwsSigv4Fields): string {
  const trimmedToken = fields.session_token.trim();
  const anyPresent =
    fields.access_key_id.trim() ||
    fields.secret_access_key.trim() ||
    fields.region.trim() !== AWS_SIGV4_DEFAULTS.region ||
    fields.service.trim() !== AWS_SIGV4_DEFAULTS.service ||
    trimmedToken;
  if (!anyPresent) return "";
  const payload: Record<string, string> = {
    access_key_id: fields.access_key_id.trim(),
    secret_access_key: fields.secret_access_key.trim(),
    region: fields.region.trim() || AWS_SIGV4_DEFAULTS.region,
    service: fields.service.trim() || AWS_SIGV4_DEFAULTS.service,
  };
  // Only include `session_token` when the user typed one — STS
  // temporary credentials need it, long-lived IAM users don't.
  if (trimmedToken) {
    payload.session_token = trimmedToken;
  }
  return JSON.stringify(payload);
}

// Derive a user-friendly credential field label/placeholder from the auth
// method + key name. Prevents confusing "API Key / Credential" + "sk-..." for
// body-injected credentials (e.g. Lark's `app_secret`) or Discord bot tokens.
function getCredentialFieldMeta(
  authMethod: string,
  authKeyName: string,
  catalogSlug?: string,
): { readonly label: string; readonly placeholder: string } {
  if (catalogSlug === "api-supabase") {
    return {
      label: "Supabase API Key",
      placeholder: "sb_secret_... or sb_publishable_...",
    };
  }
  if (authMethod === "bot_bearer") {
    return { label: "Bot Token", placeholder: "Discord bot token" };
  }
  if (authMethod === "body") {
    const fieldName = authKeyName.trim();
    if (fieldName) {
      const pretty = fieldName
        .split(/[_\-\s]+/)
        .filter(Boolean)
        .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
        .join(" ");
      return {
        label: pretty || "Credential",
        placeholder: `Enter ${fieldName}`,
      };
    }
    return { label: "Credential", placeholder: "Enter credential value" };
  }
  if (authMethod === "basic") {
    return { label: "Username:Password", placeholder: "user:pass" };
  }
  if (authMethod === "ifttt_webhook") {
    return { label: "IFTTT Webhooks key", placeholder: "Raw key from Webhooks Documentation (not a URL)" };
  }
  if (authMethod === "aws_sigv4") {
    return {
      label: "AWS Credentials",
      placeholder: "Use the structured fields below",
    };
  }
  return { label: "API Key / Credential", placeholder: "sk-..." };
}

// Auth key name input should only be shown when the user needs to pick a
// header/query/body field name. `bot_bearer` is a fixed Authorization format,
// OAuth flows handle their own token storage, and `token_exchange` ignores
// auth_key_name entirely (the credential is a structured JSON blob).
function isValidIntInRange(value: string, min: number, max: number): boolean {
  const trimmed = value.trim();
  if (!/^\d+$/.test(trimmed)) return false;
  const parsed = Number(trimmed);
  return parsed >= min && parsed <= max;
}

function shouldShowAuthKeyName(authMethod: string): boolean {
  return (
    authMethod !== "none" &&
    authMethod !== "oidc" &&
    authMethod !== "oauth2" &&
    authMethod !== "bot_bearer" &&
    authMethod !== "token_exchange" &&
    authMethod !== "aws_sigv4" &&
    authMethod !== "ifttt_webhook"
  );
}

function getAuthKeyNameLabel(authMethod: string): string {
  if (authMethod === "body") return translateUi("Body Field Name");
  if (authMethod === "header") return translateUi("Header Name");
  if (authMethod === "query") return translateUi("Query Parameter");
  return translateUi("Auth Key Name");
}

const INITIAL_FORM: FormState = {
  credential: "",
  label: "",
  endpointUrl: "",
  slug: "",
  authMethod: "bearer",
  authKeyName: "Authorization",
  nodeId: "",
  serviceType: "http",
  sshHost: "",
  sshPort: "22",
  sshCertificateAuth: true,
  sshPrincipals: "",
  sshCertificateTtlMinutes: "30",
  adminOnly: false,
  openapiSpecUrl: "",
};

function CopyableCode({ children }: { readonly children: string }) {
  useUiTranslation();
  function handleCopy() {
    void copyToClipboard(children).then(() => {
      toast.success(translateUi("Copied to clipboard"));
    });
  }

  return (
    <div className="relative">
      <pre className="whitespace-pre-wrap break-all rounded-lg bg-muted px-4 py-3.5 pr-10 min-h-[44px] font-mono text-14">
        {children}
      </pre>
      <Button
        size="icon"
        variant="ghost"
        className="absolute right-2 top-2 h-7 w-7"
        onClick={handleCopy}
      >
        <Copy className="h-3.5 w-3.5" />
      </Button>
    </div>
  );
}

function CatalogGrid({
  onSelect,
  onCustom,
  onCustomSsh,
}: {
  readonly onSelect: (entry: CatalogEntry) => void;
  readonly onCustom: () => void;
  readonly onCustomSsh: () => void;
}) {
  useUiTranslation();
  const { data: entries, isLoading } = useCatalog();
  const [search, setSearch] = useState("");

  const [choosingPostHogRegion, setChoosingPostHogRegion] = useState(false);
  const postHogEntries = entries?.filter((entry) => postHogRegion(entry)) ?? [];
  const consolidatePostHog =
    postHogEntries.length === 2 &&
    new Set(postHogEntries.map(postHogRegion)).size === 2;
  const postHogRepresentative = consolidatePostHog ? postHogEntries[0] : null;
  const matchesSearch = (entry: CatalogEntry) =>
    entry.name.toLowerCase().includes(search.toLowerCase()) ||
    entry.slug.toLowerCase().includes(search.toLowerCase());
  const filtered = entries?.filter((entry) => {
    if (postHogRepresentative && postHogRegion(entry)) {
      return entry === postHogRepresentative && postHogEntries.some(matchesSearch);
    }
    return matchesSearch(entry);
  });

  if (isLoading) {
    return (
      <div className="grid grid-cols-2 gap-3 sm:grid-cols-3">
        {Array.from({ length: 9 }, (_, i) => (
          <Skeleton key={i} className="h-[7.5rem] rounded-lg" />
        ))}
      </div>
    );
  }

  if (choosingPostHogRegion && consolidatePostHog) {
    return (
      <div className="space-y-4">
        <button
          type="button"
          onClick={() => setChoosingPostHogRegion(false)}
          className="flex items-center gap-1.5 text-13 text-muted-foreground hover:text-foreground"
        >
          <ArrowLeft className="h-3 w-3" />{translateUi("Back to catalog")}</button>
        <StepHeader
          slug={postHogRepresentative?.slug}
          iconUrl={postHogRepresentative?.icon_url}
          title={translateUi("Connect PostHog")}
          description={translateUi("Choose where your existing PostHog project is hosted.")}
        />
        <div className="grid grid-cols-2 gap-3">
          {[...postHogEntries]
            .sort((a, b) =>
              Number(postHogRegion(b) === "US") - Number(postHogRegion(a) === "US"),
            )
            .map((entry) => (
              <button
                key={entry.slug}
                type="button"
                onClick={() => onSelect(entry)}
                className="flex flex-col gap-1.5 rounded-lg border border-border p-4 text-left transition-colors hover:border-hairline-strong hover:bg-accent/40"
              >
                <span className="type-row-title">
                  {postHogRegion(entry) === "US" ? translateUi("United States") : translateUi("European Union")}
                </span>
                <span className="text-13 text-muted-foreground">
                  {new URL(entry.base_url).hostname}
                </span>
              </button>
            ))}
        </div>
      </div>
    );
  }

  return (
    <div className="space-y-4">
      <div className="relative">
        <Search className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-muted-foreground" />
        <Input
          placeholder={translateUi("Search services...")}
          value={search}
          onChange={(e) => setSearch(e.target.value)}
          className="pl-9"
        />
      </div>

      <div className="grid grid-cols-2 gap-3 md:max-h-[380px] md:overflow-y-auto md:pr-1 sm:grid-cols-3">
        <button
          type="button"
          onClick={onCustom}
          className="flex min-h-[7.5rem] flex-col items-center justify-center gap-2 rounded-lg border-2 border-dashed border-border p-4 text-center transition-colors duration-300 hover:border-hairline-strong hover:bg-accent/40"
        >
          <Globe className="h-5 w-5 text-muted-foreground" />
          <span className="type-secondary-emphasis">{translateUi("Custom Endpoint")}</span>
        </button>

        <button
          type="button"
          onClick={onCustomSsh}
          className="flex min-h-[7.5rem] flex-col items-center justify-center gap-2 rounded-lg border-2 border-dashed border-border p-4 text-center transition-colors duration-300 hover:border-hairline-strong hover:bg-accent/40"
        >
          <Terminal className="h-5 w-5 text-muted-foreground" />
          <span className="type-secondary-emphasis">{translateUi("Custom SSH")}</span>
        </button>

        {filtered?.map((entry) => (
          <button
            key={entry.slug}
            type="button"
            onClick={() =>
              entry === postHogRepresentative
                ? setChoosingPostHogRegion(true)
                : onSelect(entry)
            }
            className="flex min-h-[7.5rem] flex-col items-start gap-1.5 rounded-lg border border-border p-4 text-left transition-colors duration-300 hover:border-hairline-strong hover:bg-accent/40"
          >
            <div className="flex w-full items-start justify-between gap-2">
              <ServiceIcon slug={entry.slug} iconUrl={entry.icon_url} size="sm" />
              <div className="flex flex-wrap justify-end gap-1">
                {entry.service_type === "ssh" && (
                  <Badge variant="secondary" className="text-12">{translateUi("SSH")}</Badge>
                )}
                {entry.requires_gateway_url && (
                  <Badge variant="secondary" className="text-12">{translateUi("URL required")}</Badge>
                )}
                {entry.provider_type === "oauth2" && (
                  <Badge variant="secondary" className="text-12">{translateUi("OAuth")}</Badge>
                )}
                {entry.provider_type === "device_code" && (
                  <Badge variant="secondary" className="text-12">{translateUi("Device Code")}</Badge>
                )}
              </div>
            </div>
            <span className="line-clamp-1 w-full type-row-title">
              {entry === postHogRepresentative ? translateUi("PostHog") : entry.name}
            </span>
            <span className="line-clamp-2 w-full text-13 text-muted-foreground">
              {entry === postHogRepresentative
                ? translateUi("Connect projects and analytics in the US or EU.")
                : (entry.description ?? entry.base_url)}
            </span>
          </button>
        ))}
      </div>
    </div>
  );
}

function RoutingStep({
  catalogEntry,
  form,
  onChange,
  onDirect,
  onViaNode,
  onBack,
  isSshOnly,
  clientSource,
  onClientSourceChange,
}: {
  readonly catalogEntry: CatalogEntry | null;
  readonly form: FormState;
  readonly onChange: (updates: Partial<FormState>) => void;
  readonly onDirect: () => void;
  readonly onViaNode: () => void;
  readonly onBack: () => void;
  readonly isSshOnly: boolean;
  /** Selected OAuth client source (managed vs self) — only meaningful when
   *  the entry offers the choice and routing is Direct. */
  readonly clientSource: "managed" | "self";
  readonly onClientSourceChange: (source: "managed" | "self") => void;
}) {
  useUiTranslation();
  const { data: nodes, isLoading } = useNodes();
  const onlineNodes = nodes?.filter((n) => n.status === "online") ?? [];
  const [routingChoice, setRoutingChoice] = useState<"direct" | "node">(
    isSshOnly ? "node" : "direct",
  );
  // Node-routed services do their OAuth on the node agent, so the managed-vs-
  // self choice only applies to the Direct path (F5, merged into this screen).
  const offersClientChoice = Boolean(
    catalogEntry && entryOffersClientSourceChoice(catalogEntry),
  );
  const showClientChoice = routingChoice === "direct" && offersClientChoice;

  function handleNext() {
    if (routingChoice === "node" && !form.nodeId) return;
    if (routingChoice === "node") {
      onViaNode();
    } else {
      onDirect();
    }
  }

  return (
    <div className="space-y-4">
      <button
        type="button"
        onClick={onBack}
        className="flex items-center gap-1.5 type-row-title text-muted-foreground hover:text-foreground"
      >
        <ArrowLeft className="h-3 w-3" />{translateUi("Back to catalog")}</button>

      <StepHeader
        slug={catalogEntry?.slug}
        iconUrl={catalogEntry?.icon_url}
        title={
          catalogEntry
            ? translateUi("Configure routing for {{value1}}", { value1: catalogEntry.name })
            : translateUi("Configure routing")
        }
        description={
          catalogEntry?.description ?? translateUi("Choose how requests reach the endpoint.")
        }
      />

      <div className="space-y-3">
        <Label>{translateUi("How should requests reach this service?")}</Label>

        {!isSshOnly ? (
          <div className="grid grid-cols-2 gap-3">
            <button
              type="button"
              onClick={() => {
                setRoutingChoice("direct");
                onChange({ nodeId: "" });
              }}
              className={`flex flex-col items-center gap-2 rounded-lg border-2 p-4 text-center transition-colors duration-300 ${
                routingChoice === "direct"
                  ? "border-primary bg-primary/5"
                  : "border-border hover:border-hairline-strong"
              }`}
            >
              <Globe className="h-5 w-5" />
              <span className="type-secondary-emphasis">{translateUi("Direct")}</span>
              <span className="text-12 text-muted-foreground">{translateUi("NyxID proxies to endpoint")}</span>
            </button>
            <button
              type="button"
              disabled={catalogEntry?.auth_method === "ifttt_mcp"}
              onClick={() => setRoutingChoice("node")}
              className={`flex flex-col items-center gap-2 rounded-lg border-2 p-4 text-center transition-colors duration-300 ${
                routingChoice === "node"
                  ? "border-primary bg-primary/5"
                  : "border-border hover:border-hairline-strong"
              }`}
            >
              <Server className="h-5 w-5" />
              <span className="type-secondary-emphasis">{translateUi("Via Node")}</span>
              <span className="text-12 text-muted-foreground">
                {catalogEntry?.auth_method === "ifttt_mcp"
                  ? translateUi("IFTTT OAuth uses direct routing")
                  : translateUi("Route through credential node")}
              </span>
            </button>
          </div>
        ) : (
          <p className="text-14 text-muted-foreground">{translateUi("SSH services must be routed through a credential node.")}</p>
        )}

        {routingChoice === "node" && (
          <div className="space-y-1.5">
            <Label htmlFor="routing-node-select">{translateUi("Select Node")}</Label>
            <Select
              value={form.nodeId || undefined}
              onValueChange={(v) => onChange({ nodeId: v })}
            >
              <SelectTrigger id="routing-node-select">
                <SelectValue placeholder={translateUi("Choose a node...")} />
              </SelectTrigger>
              <SelectContent>
                {isLoading && (
                  <SelectItem value="_loading" disabled>{translateUi("Loading nodes...")}</SelectItem>
                )}
                {onlineNodes.map((node) => (
                  <SelectItem key={node.id} value={node.id}>
                    <span className="flex items-center gap-2">
                      <Server className="h-3.5 w-3.5" />
                      {node.name}
                    </span>
                  </SelectItem>
                ))}
                {!isLoading && onlineNodes.length === 0 && (
                  <SelectItem value="_none" disabled>{translateUi("No online nodes")}</SelectItem>
                )}
              </SelectContent>
            </Select>
          </div>
        )}
      </div>

      {showClientChoice && (
        <OAuthClientSourceChoice
          value={clientSource}
          onChange={onClientSourceChange}
        />
      )}

      {catalogEntry?.provider_type === "oauth2" &&
        catalogEntry.credential_mode === "admin" &&
        routingChoice === "direct" && (
          <div
            className="flex items-center gap-3 rounded-lg border border-border p-4"
            role="status"
          >
            <NyxidIcon className="h-5 w-5" alt="" />
            <div>
              <p className="type-row-title">{translateUi("NyxID managed")}</p>
              {catalogEntry.has_platform_oauth_credentials === false &&
                catalogEntry.auth_method !== "ifttt_mcp" && (
                <p className="text-13 text-muted-foreground">
                  {translateUi("Not configured")}
                </p>
              )}
            </div>
          </div>
        )}


      <Button
        variant="primary"
        className="w-full"
        onClick={handleNext}
        disabled={(routingChoice === "node" && !form.nodeId) ||
          (routingChoice === "direct" && catalogEntry?.provider_type === "oauth2" &&
            catalogEntry.credential_mode === "admin" &&
            catalogEntry.has_platform_oauth_credentials === false &&
            catalogEntry.auth_method !== "ifttt_mcp")}
      >
        {routingChoice === "node"
          ? translateUi("Next: Node Setup")
          : showClientChoice
            ? clientSource === "managed"
              ? translateUi("Next: Connect")
              : translateUi("Next: Enter Credentials")
            : catalogEntry &&
                (catalogEntry.provider_type === "oauth2" ||
                  catalogEntry.provider_type === "device_code") &&
                !entryNeedsByoCredentials(catalogEntry)
              ? translateUi("Next: Connect")
              : translateUi("Next: Enter Credentials")}
      </Button>
    </div>
  );
}

function KeyForm({
  catalogEntry,
  form,
  onChange,
  onSubmit,
  onBack,
  isPending,
}: {
  readonly catalogEntry: CatalogEntry | null;
  readonly form: FormState;
  readonly onChange: (updates: Partial<FormState>) => void;
  readonly onSubmit: () => void;
  readonly onBack: () => void;
  readonly isPending: boolean;
}) {
  useUiTranslation();
  const isCustom = catalogEntry === null;
  const endpointEditable =
    isCustom || (catalogEntry?.requires_gateway_url ?? false);
  const requiresCredential = isCustom
    ? form.authMethod !== "none"
    : (catalogEntry?.auth_method ?? "bearer") !== "none";
  const requiresEndpoint =
    isCustom || (catalogEntry?.requires_gateway_url ?? false);
  const credentialMeta = getCredentialFieldMeta(
    form.authMethod,
    form.authKeyName,
    catalogEntry?.slug,
  );
  // Live URL-format errors: only once the user has typed something, so an
  // untouched optional field stays quiet.
  const endpointUrlError =
    endpointEditable &&
    form.endpointUrl.trim().length > 0 &&
    !isValidHttpUrl(form.endpointUrl.trim())
      ? "Must be a full URL with a domain, e.g. https://api.example.com"
      : null;
  const openapiSpecUrlError =
    form.openapiSpecUrl.trim().length > 0 &&
    !isValidHttpUrl(form.openapiSpecUrl.trim())
      ? "Must be a full URL with a domain, e.g. https://api.example.com/openapi.json"
      : null;
  const isSupabase = catalogEntry?.slug === "api-supabase";

  return (
    <div className="space-y-4">
      <button
        type="button"
        onClick={onBack}
        className="flex items-center gap-1.5 type-row-title text-muted-foreground hover:text-foreground"
      >
        <ArrowLeft className="h-3 w-3" />{translateUi("Back")}</button>

      <StepHeader
        slug={catalogEntry?.slug}
        iconUrl={catalogEntry?.icon_url}
        title={
          catalogEntry ? translateUi("Configure {{value1}}", { value1: catalogEntry.name }) : translateUi("Custom endpoint")
        }
        description={
          catalogEntry?.description ??
          translateUi("Configure your custom endpoint and credentials.")
        }
      />

      {catalogEntry?.api_key_url && (
        <a
          href={catalogEntry.api_key_url}
          target="_blank"
          rel="noopener noreferrer"
          className="inline-flex items-center gap-1 type-row-title text-primary-text hover:underline"
        >{translateUi("Get API key")}<ExternalLink className="h-3 w-3" />
        </a>
      )}

      {catalogEntry?.api_key_instructions && (
        <p className="text-13 text-muted-foreground">
          {catalogEntry.api_key_instructions}
        </p>
      )}

      <div className="space-y-3">
        <div className="space-y-1.5">
          <Label htmlFor="add-key-label">{translateUi("Label ")}<span className="text-destructive">*</span>
          </Label>
          <Input
            id="add-key-label"
            placeholder={
              catalogEntry
                ? translateUi("e.g., {{value1}} - Production", { value1: catalogEntry.name })
                : translateUi("My API Key")
            }
            value={form.label}
            maxLength={200}
            onChange={(e) => onChange({ label: e.target.value })}
          />
          <p className="text-13 text-muted-foreground">{translateUi("Give it a name you'll recognize. The proxy slug is auto-generated from this.")}</p>
        </div>

        {form.authMethod === "token_exchange" &&
        (catalogEntry?.token_exchange_credential_fields?.length ?? 0) > 0 ? (
          (() => {
            const fields = catalogEntry?.token_exchange_credential_fields ?? [];
            const values = parseTokenExchangeCredential(form.credential);
            return (
              <>
                {fields.map((field) => (
                  <div key={field.name} className="space-y-1.5">
                    <Label htmlFor={`add-key-te-${field.name}`}>
                      {field.label}
                      {requiresCredential && (
                        <span className="text-destructive"> *</span>
                      )}
                    </Label>
                    <Input
                      id={`add-key-te-${field.name}`}
                      type={field.secret ? "password" : "text"}
                      placeholder={
                        field.placeholder ??
                        translateUi("Enter {{value1}}", { value1: field.label.toLowerCase() })
                      }
                      value={values[field.name] ?? ""}
                      onChange={(e) =>
                        onChange({
                          credential: composeTokenExchangeCredential({
                            ...values,
                            [field.name]: e.target.value,
                          }),
                        })
                      }
                    />
                    {field.secret && (
                      <p className="text-13 text-muted-foreground">{translateUi("Stored encrypted. NyxID exchanges this server-side for an access token and caches it -- you never have to refresh tokens, and the secret never leaves NyxID.")}</p>
                    )}
                  </div>
                ))}
              </>
            );
          })()
        ) : form.authMethod === "aws_sigv4" ? (
          (() => {
            const fields = parseAwsSigv4Credential(form.credential);
            const update = (patch: Partial<AwsSigv4Fields>) =>
              onChange({
                credential: composeAwsSigv4Credential({ ...fields, ...patch }),
              });
            return (
              <>
                <div className="space-y-1.5">
                  <Label htmlFor="add-key-aws-akid">{translateUi("Access Key ID")}{requiresCredential && (
                      <span className="text-destructive"> *</span>
                    )}
                  </Label>
                  <Input
                    id="add-key-aws-akid"
                    placeholder={translateUi("AKIA...")}
                    value={fields.access_key_id}
                    onChange={(e) => update({ access_key_id: e.target.value })}
                  />
                </div>
                <div className="space-y-1.5">
                  <Label htmlFor="add-key-aws-secret">{translateUi("Secret Access Key")}{requiresCredential && (
                      <span className="text-destructive"> *</span>
                    )}
                  </Label>
                  <Input
                    id="add-key-aws-secret"
                    type="password"
                    placeholder={translateUi("40-character secret")}
                    value={fields.secret_access_key}
                    onChange={(e) =>
                      update({ secret_access_key: e.target.value })
                    }
                  />
                  <p className="text-13 text-muted-foreground">{translateUi("Stored encrypted. The IAM policy attached to this key enforces read-only — NyxID never elevates it.")}</p>
                </div>
                <div className="grid grid-cols-2 gap-3">
                  <div className="space-y-1.5">
                    <Label htmlFor="add-key-aws-region">{translateUi("Region")}</Label>
                    <Input
                      id="add-key-aws-region"
                      placeholder="us-east-1"
                      value={fields.region}
                      onChange={(e) => update({ region: e.target.value })}
                    />
                  </div>
                  <div className="space-y-1.5">
                    <Label htmlFor="add-key-aws-service">{translateUi("Service")}</Label>
                    <Input
                      id="add-key-aws-service"
                      placeholder={translateUi("ce")}
                      value={fields.service}
                      onChange={(e) => update({ service: e.target.value })}
                    />
                  </div>
                </div>
                <p className="text-13 text-muted-foreground">{translateUi("Cost Explorer is single-region (us-east-1, service=ce). For other AWS services, change `service` to match (e.g. `s3`, `dynamodb`).")}</p>
                <div className="space-y-1.5">
                  <Label htmlFor="add-key-aws-session-token">{translateUi("Session Token")}{" "}
                    <span className="text-text-tertiary">{translateUi("(optional, for STS temporary credentials)")}</span>
                  </Label>
                  <Input
                    id="add-key-aws-session-token"
                    type="password"
                    placeholder={translateUi("Leave blank for long-lived IAM user credentials")}
                    value={fields.session_token}
                    onChange={(e) => update({ session_token: e.target.value })}
                  />
                </div>
              </>
            );
          })()
        ) : (
          <div className="space-y-1.5">
            <Label htmlFor="add-key-credential">
              {credentialMeta.label}
              {requiresCredential && (
                <span className="text-destructive"> *</span>
              )}
            </Label>
            <Input
              id="add-key-credential"
              type={requiresCredential ? "password" : "text"}
              placeholder={
                requiresCredential
                  ? credentialMeta.placeholder
                  : translateUi("No credential required for this service")
              }
              value={requiresCredential ? form.credential : ""}
              onChange={(e) => onChange({ credential: e.target.value })}
              disabled={!requiresCredential}
              className={
                !requiresCredential ? "bg-muted text-muted-foreground" : ""
              }
            />
            {!requiresCredential && (
              <p className="text-13 text-muted-foreground">{translateUi("This service can be used without storing a user credential in NyxID.")}</p>
            )}
            {requiresCredential && form.authMethod === "body" && (
              <p className="text-13 text-muted-foreground">{translateUi("NyxID injects this value into the request JSON body under the field name below.")}</p>
            )}
            {requiresCredential && form.authMethod === "bot_bearer" && (
              <p className="text-13 text-muted-foreground">{translateUi("Sent as")}{" "}
                <code className="font-mono">
                  Authorization: Bot &lt;token&gt;
                </code>
                .
              </p>
            )}
          </div>
        )}

        <div className="space-y-1.5">
          <Label htmlFor="add-key-endpoint">
            {isSupabase ? translateUi("Supabase Project URL") : translateUi("Endpoint URL")}{" "}
            {(isCustom || catalogEntry?.requires_gateway_url) && (
              <span className="text-destructive">*</span>
            )}
          </Label>
          <Input
            id="add-key-endpoint"
            placeholder={
              isSupabase
                ? "https://project-ref.supabase.co"
                : "https://api.example.com/v1"
            }
            value={form.endpointUrl}
            onChange={(e) => onChange({ endpointUrl: e.target.value })}
            readOnly={!endpointEditable}
            aria-invalid={endpointUrlError ? true : undefined}
            className={
              endpointEditable
                ? ""
                : "bg-muted text-muted-foreground cursor-default"
            }
          />
          {endpointUrlError && (
            <p className="text-13 text-destructive">{translateUi(endpointUrlError)}</p>
          )}
        </div>

        <div className="space-y-1.5">
          <Label htmlFor="add-key-openapi-spec">{translateUi("OpenAPI spec URL")}{" "}
            <span className="text-muted-foreground">{translateUi("(optional)")}</span>
          </Label>
          <Input
            id="add-key-openapi-spec"
            placeholder="https://api.example.com/openapi.json"
            value={form.openapiSpecUrl}
            onChange={(e) => onChange({ openapiSpecUrl: e.target.value })}
            type="url"
            aria-invalid={openapiSpecUrlError ? true : undefined}
          />
          {openapiSpecUrlError && (
            <p className="text-13 text-destructive">{translateUi(openapiSpecUrlError)}</p>
          )}
          <p className="text-13 text-muted-foreground">{translateUi("When set, AI agents discover concrete operations from the spec instead of being limited to a single generic proxy tool.")}</p>
        </div>

        {(isCustom || catalogEntry?.auth_method !== "none") && (
          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1.5">
              <Label htmlFor="add-key-auth-method">{translateUi("Auth Method")}</Label>
              <Select
                value={form.authMethod}
                onValueChange={(v) =>
                  onChange({
                    authMethod: v,
                    authKeyName: AUTH_METHOD_DEFAULTS[v] ?? "Authorization",
                  })
                }
              >
                <SelectTrigger id="add-key-auth-method">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="bearer">{translateUi("Bearer")}</SelectItem>
                  <SelectItem value="header">{translateUi("Header")}</SelectItem>
                  <SelectItem value="query">{translateUi("Query Parameter")}</SelectItem>
                  <SelectItem value="path">{translateUi("Path Prefix")}</SelectItem>
                  <SelectItem value="ifttt_webhook">{translateUi("IFTTT Webhooks")}</SelectItem>
                  <SelectItem value="basic">{translateUi("Basic Auth")}</SelectItem>
                  <SelectItem value="body">{translateUi("JSON Body Injection")}</SelectItem>
                  <SelectItem value="bot_bearer">{translateUi("Bot Token (Discord)")}</SelectItem>
                  <SelectItem value="token_exchange">{translateUi("Token Exchange (Lark / OAuth client_credentials)")}</SelectItem>
                  <SelectItem value="oauth2">{translateUi("OAuth 2.0")}</SelectItem>
                  <SelectItem value="oidc">{translateUi("OIDC")}</SelectItem>
                  <SelectItem value="none">{translateUi("None")}</SelectItem>
                </SelectContent>
              </Select>
            </div>
            {shouldShowAuthKeyName(form.authMethod) && (
              <div className="space-y-1.5">
                <Label htmlFor="add-key-auth-key">
                  {getAuthKeyNameLabel(form.authMethod)}
                </Label>
                <Input
                  id="add-key-auth-key"
                  placeholder={
                    form.authMethod === "body" ? "app_secret" : translateUi("Authorization")
                  }
                  value={form.authKeyName}
                  onChange={(e) => onChange({ authKeyName: e.target.value })}
                />
              </div>
            )}
          </div>
        )}
      </div>

      <DialogFooter>
        <Button
          variant="primary"
          className="w-full"
          onClick={onSubmit}
          disabled={
            isPending ||
            !form.label.trim() ||
            (requiresCredential && !form.credential.trim()) ||
            (requiresEndpoint && !form.endpointUrl.trim()) ||
            (shouldShowAuthKeyName(form.authMethod) &&
              !form.authKeyName.trim()) ||
            Boolean(endpointUrlError) ||
            Boolean(openapiSpecUrlError)
          }
        >
          {isPending ? translateUi("Connecting...") : translateUi("Connect Service")}
        </Button>
      </DialogFooter>
    </div>
  );
}

function NodeSetupStep({
  catalogEntry,
  form,
  onChange,
  onSubmit,
  onBack,
  isPending,
}: {
  readonly catalogEntry: CatalogEntry | null;
  readonly form: FormState;
  readonly onChange: (updates: Partial<FormState>) => void;
  readonly onSubmit: () => void;
  readonly onBack: () => void;
  readonly isPending: boolean;
}) {
  useUiTranslation();
  const isCustom = catalogEntry === null;
  const previewSlug =
    isCustom && form.label.trim()
      ? form.label
          .trim()
          .toLowerCase()
          .replace(/[^a-z0-9]+/g, "-")
          .replace(/^-|-$/g, "")
          .slice(0, 40)
      : "";
  const slug = catalogEntry?.slug ?? (previewSlug || "<slug>");
  const isSsh =
    catalogEntry?.service_type === "ssh" || form.serviceType === "ssh";
  // Backend types are u16 port / 15-60 min TTL; silent Number(x)||default
  // coercion would replace typos with defaults the user never chose.
  const sshPortError =
    isCustom && isSsh && !isValidIntInRange(form.sshPort, 1, 65535)
      ? "Port must be an integer between 1 and 65535"
      : null;
  const sshTtlError =
    isCustom &&
    isSsh &&
    form.sshCertificateAuth &&
    !isValidIntInRange(form.sshCertificateTtlMinutes, 15, 60)
      ? "TTL must be an integer between 15 and 60 minutes"
      : null;

  return (
    <div className="space-y-4">
      <button
        type="button"
        onClick={onBack}
        className="flex items-center gap-1.5 type-row-title text-muted-foreground hover:text-foreground"
      >
        <ArrowLeft className="h-3 w-3" />{translateUi("Back")}</button>

      <StepHeader
        slug={catalogEntry?.slug}
        iconUrl={catalogEntry?.icon_url}
        title={
          catalogEntry ? translateUi("{{value1}} — Node setup", { value1: catalogEntry.name }) : translateUi("Node setup")
        }
        description={translateUi("Configure credentials on your node agent.")}
      />

      <div className="space-y-1.5">
        <Label htmlFor="node-label">{translateUi("Label ")}<span className="text-destructive">*</span>
        </Label>
        <Input
          id="node-label"
          placeholder={catalogEntry?.name ?? translateUi("My Service")}
          value={form.label}
          maxLength={200}
          onChange={(e) => onChange({ label: e.target.value })}
        />
      </div>

      {isCustom && (
        <div className="space-y-3">
          {isSsh ? (
            <div className="space-y-3">
              <div className="grid grid-cols-2 gap-3">
                <div className="space-y-1.5">
                  <Label htmlFor="node-ssh-host">{translateUi("SSH Host")}</Label>
                  <Input
                    id="node-ssh-host"
                    placeholder={translateUi("192.168.1.100 (optional, configured on node)")}
                    value={form.sshHost}
                    onChange={(e) => onChange({ sshHost: e.target.value })}
                  />
                </div>
                <div className="space-y-1.5">
                  <Label htmlFor="node-ssh-port">{translateUi("SSH Port")}</Label>
                  <Input
                    id="node-ssh-port"
                    type="number"
                    placeholder="22"
                    value={form.sshPort}
                    onChange={(e) => onChange({ sshPort: e.target.value })}
                    aria-invalid={sshPortError ? true : undefined}
                  />
                  {sshPortError && (
                    <p className="text-13 text-destructive">{translateUi(sshPortError)}</p>
                  )}
                </div>
              </div>

              <div className="space-y-1.5">
                <Label htmlFor="node-ssh-cert-auth">{translateUi("Certificate Auth")}</Label>
                <Select
                  value={form.sshCertificateAuth ? "enabled" : "disabled"}
                  onValueChange={(v) =>
                    onChange({ sshCertificateAuth: v === "enabled" })
                  }
                >
                  <SelectTrigger id="node-ssh-cert-auth">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="enabled">{translateUi("Enabled")}</SelectItem>
                    <SelectItem value="disabled">{translateUi("Disabled (transport only)")}</SelectItem>
                  </SelectContent>
                </Select>
              </div>

              {form.sshCertificateAuth && (
                <>
                  <div className="space-y-1.5">
                    <Label htmlFor="node-ssh-principals">{translateUi("Allowed Principals")}{" "}
                      <span className="text-destructive">*</span>
                    </Label>
                    <Input
                      id="node-ssh-principals"
                      placeholder={translateUi("ubuntu, deploy")}
                      value={form.sshPrincipals}
                      onChange={(e) =>
                        onChange({ sshPrincipals: e.target.value })
                      }
                    />
                    <p className="text-13 text-muted-foreground">{translateUi("Comma-separated Unix usernames for certificate login")}</p>
                  </div>
                  <div className="space-y-1.5">
                    <Label htmlFor="node-ssh-ttl">{translateUi("Certificate TTL (minutes)")}</Label>
                    <Input
                      id="node-ssh-ttl"
                      type="number"
                      placeholder="30"
                      value={form.sshCertificateTtlMinutes}
                      onChange={(e) =>
                        onChange({ sshCertificateTtlMinutes: e.target.value })
                      }
                      aria-invalid={sshTtlError ? true : undefined}
                    />
                    {sshTtlError && (
                      <p className="text-13 text-destructive">{translateUi(sshTtlError)}</p>
                    )}
                    <p className="text-13 text-muted-foreground">{translateUi("15-60 minutes. Shorter is more secure.")}</p>
                  </div>
                </>
              )}
            </div>
          ) : (
            <>
              <div className="space-y-1.5">
                <Label htmlFor="node-endpoint">{translateUi("Endpoint URL")}</Label>
                <Input
                  id="node-endpoint"
                  placeholder="https://api.example.com/v1"
                  value={form.endpointUrl}
                  onChange={(e) => onChange({ endpointUrl: e.target.value })}
                />
                <p className="text-13 text-muted-foreground">{translateUi("The target URL configured on your node agent")}</p>
              </div>
            </>
          )}

          {!isSsh && (
            <div className="grid grid-cols-2 gap-3">
              <div className="space-y-1.5">
                <Label htmlFor="node-auth-method">{translateUi("Auth Method")}</Label>
                <Select
                  value={form.authMethod}
                  onValueChange={(v) =>
                    onChange({
                      authMethod: v,
                      authKeyName: AUTH_METHOD_DEFAULTS[v] ?? "Authorization",
                    })
                  }
                >
                  <SelectTrigger id="node-auth-method">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="bearer">{translateUi("Bearer")}</SelectItem>
                    <SelectItem value="header">{translateUi("Header")}</SelectItem>
                    <SelectItem value="query">{translateUi("Query Parameter")}</SelectItem>
                    <SelectItem value="path">{translateUi("Path Prefix")}</SelectItem>
                    <SelectItem value="ifttt_webhook">{translateUi("IFTTT Webhooks")}</SelectItem>
                    <SelectItem value="basic">{translateUi("Basic Auth")}</SelectItem>
                    <SelectItem value="body">{translateUi("JSON Body Injection")}</SelectItem>
                    <SelectItem value="bot_bearer">{translateUi("Bot Token (Discord)")}</SelectItem>
                    <SelectItem value="oauth2">{translateUi("OAuth 2.0")}</SelectItem>
                    <SelectItem value="oidc">{translateUi("OIDC")}</SelectItem>
                    <SelectItem value="none">{translateUi("None")}</SelectItem>
                  </SelectContent>
                </Select>
              </div>
              {shouldShowAuthKeyName(form.authMethod) && (
                <div className="space-y-1.5">
                  <Label htmlFor="node-auth-key">
                    {getAuthKeyNameLabel(form.authMethod)}
                  </Label>
                  <Input
                    id="node-auth-key"
                    placeholder={
                      form.authMethod === "body"
                        ? "app_secret"
                        : translateUi("Authorization")
                    }
                    value={form.authKeyName}
                    onChange={(e) => onChange({ authKeyName: e.target.value })}
                  />
                </div>
              )}
            </div>
          )}
        </div>
      )}

      <div className="rounded-lg border border-border bg-muted/50 p-4 space-y-3">
        <div className="flex items-center gap-2">
          <Terminal className="h-4 w-4 text-primary-text" />
          <p className="type-row-title">{translateUi("Node Setup Instructions")}</p>
        </div>

        {isSsh ? (
          <div className="space-y-2">
            <p className="text-13 text-muted-foreground">{translateUi("The SSH service will be created with certificate-based authentication. After creation, full setup instructions (CA key, sshd_config, node agent setup) will be available on the service detail page.")}</p>
          </div>
        ) : (
          <div className="space-y-3">
            <p className="text-13 text-muted-foreground">{translateUi("Run this on your node to auto-setup credentials. It detects the service type and guides you through the right flow:")}</p>
            <CopyableCode>
              {`nyxid node credentials setup --service ${slug || "<slug>"}`}
            </CopyableCode>
            {isCustom && (
              <p className="text-13 text-muted-foreground">{translateUi("The exact service slug will be shown on the service detail page after creation. Update the")}{" "}
                <code className="text-14">--service</code>{translateUi(" flag accordingly.")}</p>
            )}
            {catalogEntry?.api_key_url && (
              <a
                href={catalogEntry.api_key_url}
                target="_blank"
                rel="noopener noreferrer"
                className="inline-flex items-center gap-1 type-row-title text-primary-text hover:underline"
              >{translateUi("Get API key")}<ExternalLink className="h-3 w-3" />
              </a>
            )}
          </div>
        )}
      </div>

      <DialogFooter>
        <Button
          variant="primary"
          className="w-full"
          onClick={onSubmit}
          disabled={
            isPending ||
            !form.label.trim() ||
            Boolean(sshPortError) ||
            Boolean(sshTtlError) ||
            (isCustom &&
              isSsh &&
              form.sshCertificateAuth &&
              !form.sshPrincipals.trim())
          }
        >
          {isPending ? translateUi("Connecting...") : translateUi("Connect Service")}
        </Button>
      </DialogFooter>
    </div>
  );
}

async function cleanupPendingAuthKey(
  key: KeyInfo | null,
  options: { readonly protectExistingKey?: boolean } = {},
) {
  if (options.protectExistingKey) return;
  if (key?.status !== "pending_auth") return;
  try {
    await api.delete<void>(
      `/keys/${encodeURIComponent(key.id)}?only_if_pending=true`,
    );
  } catch {
    // Best effort only. The detail page still exposes Delete Service
    // for any pending placeholder that survives this cleanup.
  }
}

/**
 * Whether this catalog entry needs the BYO Custom-App credential form before
 * the provider hand-off. `both`-mode providers with a provisioned platform
 * OAuth app skip it (one-click connect,
 * docs/ONE_CLICK_OAUTH_CONNECTORS_SPEC.md); BYO stays reachable through the
 * "Use your own OAuth app" secondary action on the OAuth step. An absent
 * `has_platform_oauth_credentials` (older backend) falls back to the form.
 */
function entryNeedsByoCredentials(entry: CatalogEntry): boolean {
  if (entry.credential_mode === "user") return true;
  return (
    entry.credential_mode === "both" &&
    entry.has_platform_oauth_credentials !== true
  );
}

/**
 * Whether the user is offered an explicit choice between NyxID-managed and
 * self-managed OAuth clients (the `client_source` selection step). Only `both`
 * mode with a provisioned platform app supports BOTH sources; `admin` is
 * managed-only (no BYO), `user`/`both`-without-creds is self-only, and neither
 * needs a choice screen.
 */
function entryOffersClientSourceChoice(entry: CatalogEntry): boolean {
  const isOAuthLike =
    (entry.provider_type === "oauth2" ||
      entry.provider_type === "device_code") &&
    Boolean(entry.provider_config_id);
  return (
    isOAuthLike &&
    entry.credential_mode === "both" &&
    entry.has_platform_oauth_credentials === true
  );
}

function isDevMockMode(): boolean {
  return (
    import.meta.env.DEV &&
    new URLSearchParams(window.location.search).has("mock")
  );
}

export interface AuthorizationAttempt {
  readonly keyId: string;
  readonly attemptId: string;
  readonly previousAuthorizationAt: string | null | undefined;
}

function mergeScopes(
  ...groups: readonly (readonly string[])[]
): readonly string[] {
  return [...new Set(groups.flat())];
}

function OAuthStep({
  catalogEntry,
  ensureKey,
  onKeyCleared,
  onBack,
  onComplete,
  onAuthorizationPending,
  onAuthorizationAborted,
  platformScopeAllowlist,
  targetOrgId,
  reconnectMode,
  imageConsentKey,
  lockedScopes = [],
  grantedScopes = [],
  prefillScopes = [],
  launch,
  flow,
  onPopupViewResult,
  onPopupDismiss,
}: {
  readonly catalogEntry: CatalogEntry;
  readonly ensureKey: () => Promise<KeyInfo>;
  readonly onKeyCleared: () => void;
  readonly onBack: () => void;
  readonly onComplete: (keyId: string) => void;
  /** See `AddKeyDialog`'s prop of the same name. */
  readonly onAuthorizationPending?: (attempt: AuthorizationAttempt) => void;
  readonly onAuthorizationAborted?: (attemptId: string) => void;
  /**
   * When this connection rides the shared platform app, the scopes it may
   * request (`platform_scope_allowlist`). Passed only on the platform path so
   * the picker disables non-grantable pills; `null` on BYO/reconnect.
   */
  readonly platformScopeAllowlist?: readonly string[] | null;
  /** When set, initiate the OAuth flow under this org's scope. */
  readonly targetOrgId: string | null;
  readonly reconnectMode: boolean;
  readonly imageConsentKey?: KeyInfo | null;
  /**
   * Subset of granted scopes that can't be removed (provider `scope_removal`
   * is `unsupported`, e.g. GitHub).
   */
  readonly lockedScopes?: readonly string[];
  /**
   * The connection's currently-granted scopes when editing (NyxID#917).
   * Drives the change summary + removal warning, and seeds the selection.
   */
  readonly grantedScopes?: readonly string[];
  /** Additional normalized scopes requested by an assistant action. */
  readonly prefillScopes?: readonly string[];
  readonly launch?: "popup";
  readonly flow?: OAuthFlowKind;
  readonly onPopupViewResult?: (keyId: string) => boolean;
  readonly onPopupDismiss: () => void;
}) {
  useUiTranslation();
  const { mutateAsync: initiateOAuthAsync, isPending: oauthInitiatePending } =
    useInitiateOAuth();
  const [error, setError] = useState<string | null>(null);
  // Scope picker (NyxID#917): seed from the connection's granted scopes when
  // editing an existing connection, otherwise the provider's defaults (all
  // pre-selected) so an unedited add requests today's scopes. The full
  // selection is sent as `scopeOverride`.
  const [scopeSelection, setSelectedScopes] = useState<readonly string[]>(
    mergeScopes(
      grantedScopes.length > 0
        ? grantedScopes
        : (catalogEntry.default_scopes ?? []),
      prefillScopes,
    ),
  );
  const selectedScopes = includeRequiredScopes(
    scopeSelection,
    catalogEntry.scope_catalog ?? [],
    catalogEntry.slug,
  );
  // In-dialog authorization handoff. The whole-tab `hardRedirect` this
  // replaced destroyed any surface hosting the dialog — fatal for the
  // assistant's in-chat connect card, which cannot survive its own tab
  // navigating to GitHub. Instead we keep the dialog mounted, show the
  // authorization URL as an explicit user-clicked link (a real user gesture,
  // so no popup blocker is involved), and poll the placeholder key until the
  // provider callback lands. Same shape DeviceCodeStep already uses.
  const [authorizationUrl, setAuthorizationUrl] = useState<string | null>(null);
  const [pendingKeyId, setPendingKeyId] = useState<string | null>(null);
  const [authorizationAttemptId, setAuthorizationAttemptId] = useState<
    string | null
  >(null);
  const [previousAuthorizationAt, setPreviousAuthorizationAt] = useState<
    string | null | undefined
  >(undefined);
  const [popupMayBeClosed, setPopupMayBeClosed] = useState(false);
  const [openedManually, setOpenedManually] = useState(false);
  const authorizing = authorizationUrl !== null;
  const pendingKey = useKeyAuthorizationStatus(
    pendingKeyId,
    authorizing,
    previousAuthorizationAt,
    authorizationAttemptId ?? undefined,
  );
  const authorizationStatus = pendingKey.data?.status;
  const authorizationAdvanced =
    previousAuthorizationAt === undefined ||
    (pendingKey.data?.last_authorized_at != null &&
      pendingKey.data.last_authorized_at !== previousAuthorizationAt);
  const authorized =
    authorizationStatus === KEY_AUTH_ACTIVE &&
    authorizationAdvanced &&
    (!imageConsentKey ||
      (pendingKey.data?.api_key_id === imageConsentKey.api_key_id &&
        hasImageGrant(pendingKey.data?.granted_scopes)));
  const authorizationFailed = authorizationStatus === KEY_AUTH_FAILED;
  const popupRef = useRef<OAuthPopupHandle | null>(null);
  const launchIdRef = useRef<string | null>(null);
  const generationRef = useRef(0);
  const announcedAttemptIdRef = useRef<string | null>(null);
  const authorizationTerminalRef = useRef(false);
  const authorizationAbortedRef = useRef(onAuthorizationAborted);
  const [activeLaunchId, setActiveLaunchId] = useState<string | null>(null);
  const submittedScopes = useMemo(
    () => {
      if (imageConsentKey) return imageScopes(grantedScopes);
      if (catalogEntry.supports_oauth_scopes === false) return [];
      return platformScopeAllowlist
        ? selectedScopes.filter((scope) => includesScope(catalogEntry.slug, platformScopeAllowlist, scope))
        : selectedScopes;
    },
    [catalogEntry.slug, catalogEntry.supports_oauth_scopes, platformScopeAllowlist, selectedScopes, imageConsentKey, grantedScopes],
  );

  useEffect(() => {
    authorizationAbortedRef.current = onAuthorizationAborted;
  }, [onAuthorizationAborted]);

  useEffect(() => {
    if (authorized || authorizationFailed) {
      authorizationTerminalRef.current = true;
      announcedAttemptIdRef.current = null;
    }
  }, [authorizationFailed, authorized]);

  const announceAuthorization = useCallback(
    (keyId: string, baseline: string | null | undefined) => {
      const attemptId = crypto.randomUUID();
      authorizationTerminalRef.current = false;
      announcedAttemptIdRef.current = attemptId;
      setAuthorizationAttemptId(attemptId);
      onAuthorizationPending?.({
        keyId,
        attemptId,
        previousAuthorizationAt: baseline,
      });
      return attemptId;
    },
    [onAuthorizationPending],
  );

  const abortAnnouncedAuthorization = useCallback(() => {
    const attemptId = announcedAttemptIdRef.current;
    if (!attemptId || authorizationTerminalRef.current) return;
    announcedAttemptIdRef.current = null;
    authorizationAbortedRef.current?.(attemptId);
  }, []);

  const retryPopup = useCallback(async () => {
    if (!catalogEntry.provider_config_id || !pendingKeyId || !flow) {
      throw new Error("OAuth retry is unavailable");
    }
    setError(null);
    let announcedAttemptId: string | null = null;
    try {
      if (
        imageConsentKey &&
        (!pendingKey.data ||
          authorizationAdvanced ||
          pendingKey.data.api_key_id !== imageConsentKey.api_key_id ||
          !needsImageConsent(pendingKey.data))
      ) {
        throw new Error("Connection changed during image consent");
      }
      const response = await initiateOAuthAsync({
        providerId: catalogEntry.provider_config_id,
        scopeOverride: submittedScopes,
        ...(imageConsentKey ? { allowImages: true } : {}),
        keyId: pendingKeyId,
        flow,
        ...(targetOrgId ? { targetOrgId } : {}),
      });
      const nextNonce = response.attempt_nonce;
      if (
        !nextNonce ||
        !oauthAttemptNonceSchema.safeParse(nextNonce).success ||
        validateAuthorizationUrl(response.authorization_url, nextNonce, undefined, !!imageConsentKey) === null
      ) {
        throw new Error("OAuth retry returned an invalid authorization URL");
      }
      announcedAttemptId = announceAuthorization(
        pendingKeyId,
        previousAuthorizationAt,
      );
      setAuthorizationUrl(response.authorization_url);
      return { nextNonce, url: response.authorization_url };
    } catch (retryError) {
      if (announcedAttemptIdRef.current === announcedAttemptId) {
        abortAnnouncedAuthorization();
      }
      setError(
        retryError instanceof ApiError
          ? retryError.message
          : "Failed to restart OAuth flow",
      );
      throw retryError;
    }
  }, [
    abortAnnouncedAuthorization,
    announceAuthorization,
    catalogEntry.provider_config_id,
    authorizationAdvanced,
    pendingKey.data,
    flow,
    imageConsentKey,
    initiateOAuthAsync,
    pendingKeyId,
    previousAuthorizationAt,
    submittedScopes,
    targetOrgId,
  ]);

  const handlePopupViewResult = useCallback(
    (keyId: string) => {
      const handled = onPopupViewResult?.(keyId) ?? false;
      if (handled && launchIdRef.current) {
        useOAuthPopupStore.getState().end(launchIdRef.current);
      }
      return handled;
    },
    [onPopupViewResult],
  );
  const handlePopupDismiss = useCallback(() => {
    const launchId = launchIdRef.current;
    popupRef.current?.close();
    popupRef.current = null;
    if (launchId) useOAuthPopupStore.getState().end(launchId);
    onPopupDismiss();
  }, [onPopupDismiss]);
  useOAuthPopupReceiver({
    launchId: activeLaunchId,
    onRetry: retryPopup,
    onViewResult: handlePopupViewResult,
    onDismiss: handlePopupDismiss,
  });

  useEffect(() => {
    return () => {
      generationRef.current += 1;
      abortAnnouncedAuthorization();
      popupRef.current?.close();
      const launchId = launchIdRef.current;
      if (launchId) useOAuthPopupStore.getState().end(launchId);
    };
  }, [abortAnnouncedAuthorization]);

  useEffect(() => {
    if (!authorizing || launch !== "popup" || !popupRef.current) return;
    const timer = window.setInterval(() => {
      if (popupRef.current?.isClosed()) {
        setPopupMayBeClosed(true);
        window.clearInterval(timer);
      }
    }, POPUP_CLOSED_POLL_MS);
    return () => window.clearInterval(timer);
  }, [authorizing, launch]);

  const startOverAfterClosedHint = useCallback(() => {
    abortAnnouncedAuthorization();
    const launchId = launchIdRef.current;
    popupRef.current?.close();
    popupRef.current = null;
    launchIdRef.current = null;
    setActiveLaunchId(null);
    if (launchId) useOAuthPopupStore.getState().end(launchId);
    setPopupMayBeClosed(false);
    setAuthorizationUrl(null);
    setPendingKeyId(null);
    setAuthorizationAttemptId(null);
    setPreviousAuthorizationAt(undefined);
  }, [abortAnnouncedAuthorization]);

  async function handleConnect() {
    const popup = launch === "popup" ? openOAuthPopup() : null;
    if (!catalogEntry.provider_config_id) {
      popup?.close();
      return;
    }
    const generation = generationRef.current + 1;
    generationRef.current = generation;
    setPopupMayBeClosed(false);
    setOpenedManually(false);
    if (popup) {
      const began = useOAuthPopupStore.getState().begin({
        launchId: popup.launchId,
        nonce: null,
        keyId: null,
        slug: catalogEntry.slug,
        startedAt: Date.now(),
      });
      if (!began) {
        popup.close();
        setError("Another connection is already in progress");
        return;
      }
      popupRef.current = popup;
      launchIdRef.current = popup.launchId;
      setActiveLaunchId(popup.launchId);
    }
    setError(null);
    // On the managed path, never submit a scope the shared app can't grant —
    // catalog defaults may include scopes outside the allowlist (e.g. a Google
    // row that carried Drive from its BYO era). The picker shows those gated,
    // but we also drop them from the submitted set so a plain Connect can't be
    // rejected by the backend allowlist for scopes the user never chose.
    let key: KeyInfo | null = null;
    try {
      key = await ensureKey();
      if (generationRef.current !== generation) return;
      if (popup) {
        useOAuthPopupStore.getState().setKeyId(popup.launchId, key.id);
      }
      // The development mock has no external provider callback to return
      // through. Preserve the real state machine by advancing this same
      // OAuth step to the shipped verify step after the mock key is created.
      if (isDevMockMode()) {
        onComplete(key.id);
        return;
      }
      const response = await initiateOAuthAsync({
        providerId: catalogEntry.provider_config_id,
        ...(launch === "popup" ? {} : { redirectPath: `/keys/${key.id}` }),
        scopeOverride: submittedScopes,
        ...(imageConsentKey ? { allowImages: true } : {}),
        // Multi-connection: thread the placeholder's id so the OAuth
        // callback writes the resulting tokens straight onto THIS
        // `UserApiKey` (via its `connection_id`) instead of taking
        // the legacy `user_provider_tokens` path. Without this, a
        // second add to the same provider would leave the freshly-
        // minted placeholder stuck in `pending_auth` while the token
        // landed on the legacy row.
        keyId: key.id,
        ...(flow ? { flow } : {}),
        ...(targetOrgId ? { targetOrgId } : {}),
      });
      if (generationRef.current !== generation) return;
      const baseline = reconnectMode
        ? (key.last_authorized_at ?? null)
        : undefined;
      let nonce: string | undefined;
      let validatedAuthorizationUrl: URL | null = null;
      if (launch === "popup") {
        nonce = response.attempt_nonce;
        validatedAuthorizationUrl = validateHttpAuthorizationUrl(
          response.authorization_url,
        );
        if (validatedAuthorizationUrl === null || (imageConsentKey && !nonce)) {
          throw new Error(
            "OAuth provider returned an invalid authorization URL",
          );
        }
        // Present-but-malformed is a broken contract and throws; absent means
        // a pre-nonce backend and degrades to the manual link below. An empty
        // string counts as malformed on purpose — a backend that sends the
        // field must send a valid one.
        if (nonce !== undefined) {
          if (!oauthAttemptNonceSchema.safeParse(nonce).success) {
            throw new Error("OAuth provider returned an invalid attempt nonce");
          }
          if (
            validateAuthorizationUrl(response.authorization_url, nonce, undefined, !!imageConsentKey) === null
          ) {
            throw new Error(
              "OAuth provider returned an invalid authorization URL",
            );
          }
        }
      }
      // Normalized only on the popup path; the legacy (non-popup) anchor still
      // renders the backend's raw string, unvalidated, as it always has.
      const authorizationHref =
        validatedAuthorizationUrl?.href ?? response.authorization_url;
      setPendingKeyId(key.id);
      setPreviousAuthorizationAt(baseline);
      setAuthorizationUrl(authorizationHref);
      // The handoff to the provider is the point of no return for this
      // dialog's callbacks: from here the user may never come back to it.
      announceAuthorization(key.id, baseline);
      if (launch === "popup" && popup) {
        const releasePopupToManualLink = () => {
          popup.close();
          useOAuthPopupStore.getState().end(popup.launchId);
          if (popupRef.current?.launchId === popup.launchId) {
            popupRef.current = null;
          }
          if (launchIdRef.current === popup.launchId) {
            launchIdRef.current = null;
            setActiveLaunchId(null);
          }
        };
        // Frontend-first rollout can briefly pair this UI with a backend that
        // predates the nonce contract. Keep the validated manual link usable.
        if (!nonce) {
          releasePopupToManualLink();
          return;
        }
        useOAuthPopupStore.getState().setNonce(popup.launchId, nonce);
        try {
          await popup.navigate(authorizationHref, nonce, catalogEntry.name);
        } catch {
          if (generationRef.current !== generation) return;
          // A cold interstitial or detached popup does not invalidate the
          // server-side attempt. Poll it and retain the explicit manual link.
          releasePopupToManualLink();
        }
      }
    } catch (err) {
      if (generationRef.current !== generation) return;
      abortAnnouncedAuthorization();
      popup?.close();
      if (popup) useOAuthPopupStore.getState().end(popup.launchId);
      popupRef.current = null;
      launchIdRef.current = null;
      setActiveLaunchId(null);
      setPendingKeyId(null);
      setAuthorizationAttemptId(null);
      setPreviousAuthorizationAt(undefined);
      setAuthorizationUrl(null);
      await cleanupPendingAuthKey(key, { protectExistingKey: reconnectMode });
      if (!reconnectMode) {
        onKeyCleared();
      }
      const message =
        err instanceof ApiError ? err.message : "Failed to start OAuth flow";
      setError(message);
    }
  }

  if (authorizing) {
    return (
      <div className="space-y-4">
        <StepHeader
          slug={catalogEntry?.slug}
          iconUrl={catalogEntry?.icon_url}
          title={translateUi("Authorize {{value1}}", { value1: catalogEntry.name })}
          description={translateUi("Open {{value1}} to approve access. Leave this open — it updates automatically when you're done.", { value1: catalogEntry.name })}
        />

        <a
          href={authorizationUrl}
          onClick={() => setOpenedManually(true)}
          target="_blank"
          rel="noopener noreferrer"
          className="flex w-full items-center justify-center gap-2 rounded-lg bg-primary px-3 py-2 type-row-title text-primary-foreground transition-opacity hover:opacity-90"
        >
          <ExternalLink className="h-4 w-4" />{translateUi("Open ")}{catalogEntry.name}
        </a>

        <div
          className="flex items-center gap-2 rounded-lg border border-hairline bg-overlay px-3 py-2 text-14"
          role="status"
          aria-live="polite"
        >
          {authorized ? (
            <>
              <CheckCircle2 className="h-3.5 w-3.5 shrink-0 text-success" />
              <span className="text-foreground">{translateUi("Connected. Credential sealed in NyxID's vault.")}</span>
            </>
          ) : authorizationFailed ? (
            <>
              <AlertCircle className="h-3.5 w-3.5 shrink-0 text-destructive" />
              <span className="text-destructive">{translateUi("Authorization was denied or expired.")}</span>
            </>
          ) : popupMayBeClosed ? (
            <>
              <AlertCircle className="h-3.5 w-3.5 shrink-0 text-warning" />
              <span className="text-foreground">{translateUi("The provider window may have closed. If it is still open, finish there; otherwise start again.")}</span>
            </>
          ) : (
            <>
              <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-text-tertiary" />
              <span className="text-muted-foreground">{translateUi("Waiting for ")}{catalogEntry.name}…
              </span>
            </>
          )}
        </div>

        {authorized && imageConsentKey ? (
          <a href="/assistant/approvals" className="block text-14 text-primary underline">
            {translateUi("Grant agents permanent permissions again in Approvals the next time they ask.")}
          </a>
        ) : null}

        {authorized && pendingKeyId ? (
          <Button
            variant="primary"
            className="w-full"
            onClick={() => {
              const launchId = launchIdRef.current;
              if (launchId) useOAuthPopupStore.getState().end(launchId);
              onComplete(pendingKeyId);
            }}
          >{translateUi("Continue")}</Button>
        ) : null}

        {authorizationFailed && (
          <Button
            variant="outline"
            className="w-full"
            onClick={() => {
              setAuthorizationUrl(null);
              setPendingKeyId(null);
              setPreviousAuthorizationAt(undefined);
            }}
          >{translateUi("Try again")}</Button>
        )}

        {(popupMayBeClosed || (imageConsentKey && openedManually)) && !authorized && !authorizationFailed ? (
          <Button
            variant="outline"
            className="w-full"
            onClick={startOverAfterClosedHint}
          >{translateUi("Start again")}</Button>
        ) : null}
      </div>
    );
  }

  return (
    <div className="space-y-4">
      <button
        type="button"
        onClick={onBack}
        className="flex items-center gap-1.5 type-row-title text-muted-foreground hover:text-foreground"
      >
        <ArrowLeft className="h-3 w-3" />{translateUi("Back")}</button>

      <StepHeader
        slug={catalogEntry?.slug}
        iconUrl={catalogEntry?.icon_url}
        title={reconnectMode ? translateUi("Reconnect to {{service}}", { service: catalogEntry.name }) : translateUi("Connect to {{service}}", { service: catalogEntry.name })}
        description={imageConsentKey
          ? translateUi("Sign in to the same account to allow images. No post will be sent. This updates the connection version, so you’ll need to grant agents permanent permissions again for this connection.")
          : translateUi("This service uses OAuth to authenticate. Click the button below to connect your account.")}
      />

      {!imageConsentKey && catalogEntry.supports_oauth_scopes !== false && (
        <UpstreamScopePicker
          catalogSlug={catalogEntry.slug}
          catalog={catalogEntry.scope_catalog ?? []}
          defaultScopes={catalogEntry.default_scopes ?? []}
          value={selectedScopes}
          onChange={setSelectedScopes}
          lockedScopes={lockedScopes}
          grantedScopes={reconnectMode ? grantedScopes : undefined}
          providerName={catalogEntry.name}
          platformAllowlist={platformScopeAllowlist}
          idPrefix="oauth-scope"
        />
      )}

      {error && (
        <div className="rounded-lg bg-destructive/10 p-3 text-14 text-destructive">
          {translateUi(imageConsentKey ? error.replace(/^Bad request: /, "") : error)}
        </div>
      )}

      <Button
        variant="primary"
        className="w-full"
        onClick={() => void handleConnect()}
        disabled={oauthInitiatePending}
      >
        {oauthInitiatePending ? (
          <>
            <ButtonIcon>
              <Loader2 className="h-3 w-3 animate-spin" />
            </ButtonIcon>{translateUi("Connecting...")}</>
        ) : (
          <>
            <ButtonIcon>
              <ExternalLink className="h-4 w-4" />
            </ButtonIcon>
            {imageConsentKey ? translateUi("Allow images") : <>{translateUi("Connect with ")}{catalogEntry.name}</>}
          </>
        )}
      </Button>
    </div>
  );
}

type DeviceFlowStep =
  "configure" | "requesting" | "show_code" | "success" | "error";

function DeviceCodeStep({
  catalogEntry,
  ensureKey,
  onKeyCleared,
  // Renamed locally so the in-component `onBack` (defined below) can wrap it
  // with placeholder cleanup. Every existing `onClick={onBack}` in the JSX
  // below now goes through the wrapper without further changes (NyxID#706).
  onBack: parentOnBack,
  onComplete,
  onAuthorizationPending,
  onAuthorizationAborted,
  targetOrgId,
  reconnectMode,
  lockedScopes = [],
  grantedScopes = [],
  prefillScopes = [],
}: {
  readonly catalogEntry: CatalogEntry;
  readonly ensureKey: () => Promise<KeyInfo>;
  readonly onKeyCleared: () => void;
  readonly onBack: () => void;
  readonly onComplete: (keyId: string) => void;
  /** See `AddKeyDialog`'s prop of the same name. */
  readonly onAuthorizationPending?: (attempt: AuthorizationAttempt) => void;
  readonly onAuthorizationAborted?: (attemptId: string) => void;
  /** When set, initiate the device-code flow under this org's scope. */
  readonly targetOrgId: string | null;
  readonly reconnectMode: boolean;
  /** Subset of granted scopes that can't be removed (see `OAuthStep`). */
  readonly lockedScopes?: readonly string[];
  /** The connection's currently-granted scopes when editing (see `OAuthStep`). */
  readonly grantedScopes?: readonly string[];
  /** Additional normalized scopes requested by an assistant action. */
  readonly prefillScopes?: readonly string[];
}) {
  useUiTranslation();
  const [flowStep, setFlowStep] = useState<DeviceFlowStep>("configure");
  const [userCode, setUserCode] = useState("");
  const [verificationUri, setVerificationUri] = useState("");
  const [errorMessage, setErrorMessage] = useState("");
  const [secondsRemaining, setSecondsRemaining] = useState(0);
  const [createdKeyId, setCreatedKeyId] = useState<string | null>(null);
  // Scope picker selection (NyxID#917): granted scopes when editing an
  // existing connection, else provider defaults. Only used for non-openai
  // device-code providers (openai rejects scopes).
  const [selectedScopes, setSelectedScopes] = useState<readonly string[]>(
    mergeScopes(
      grantedScopes.length > 0
        ? grantedScopes
        : (catalogEntry.default_scopes ?? []),
      prefillScopes,
    ),
  );

  const pollTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const countdownTimerRef = useRef<ReturnType<typeof setInterval> | null>(null);
  const isMountedRef = useRef(true);
  // Mirrors `createdKeyId` for the unmount-time DELETE. The closure inside
  // useEffect's cleanup can only see values captured at mount, so a ref is the
  // only way to reach the *current* placeholder id at teardown (NyxID#706).
  const createdKeyIdRef = useRef<string | null>(null);
  const announcedAttemptIdRef = useRef<string | null>(null);
  const authorizationTerminalRef = useRef(false);
  const authorizationAbortedRef = useRef(onAuthorizationAborted);

  const initiateMutation = useInitiateDeviceCode();
  const pollMutation = usePollDeviceCode();

  useEffect(() => {
    authorizationAbortedRef.current = onAuthorizationAborted;
  }, [onAuthorizationAborted]);

  const abortAnnouncedAuthorization = useCallback(() => {
    const attemptId = announcedAttemptIdRef.current;
    if (!attemptId || authorizationTerminalRef.current) return;
    announcedAttemptIdRef.current = null;
    authorizationAbortedRef.current?.(attemptId);
  }, []);

  const announceAuthorization = useCallback(
    (key: KeyInfo) => {
      const attemptId = crypto.randomUUID();
      authorizationTerminalRef.current = false;
      announcedAttemptIdRef.current = attemptId;
      onAuthorizationPending?.({
        keyId: key.id,
        attemptId,
        previousAuthorizationAt: reconnectMode
          ? (key.last_authorized_at ?? null)
          : undefined,
      });
    },
    [onAuthorizationPending, reconnectMode],
  );

  useEffect(() => {
    createdKeyIdRef.current = createdKeyId;
  }, [createdKeyId]);

  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
      abortAnnouncedAuthorization();
      if (pollTimerRef.current) {
        clearTimeout(pollTimerRef.current);
        pollTimerRef.current = null;
      }
      if (countdownTimerRef.current) {
        clearInterval(countdownTimerRef.current);
        countdownTimerRef.current = null;
      }
      // Fire-and-forget cleanup of any still-pending placeholder. The
      // `?only_if_pending=true` guard makes this a no-op if the user happened
      // to complete authorization in the same tick (the `complete` poll
      // branch clears the ref so the typical success path skips it entirely).
      const orphan = reconnectMode ? null : createdKeyIdRef.current;
      if (orphan) {
        createdKeyIdRef.current = null;
        void api
          .delete<void>(
            `/keys/${encodeURIComponent(orphan)}?only_if_pending=true`,
          )
          .catch(() => {
            // Best effort only.
          });
      }
    };
  }, [abortAnnouncedAuthorization, reconnectMode]);

  // User-driven exit paths (Back / Cancel buttons, `expired`/`denied` poll
  // outcomes). Awaits the DELETE so the parent's `authKey` state is consistent
  // before the user can re-enter the step; the unmount cleanup is the
  // backstop for tab-close / dialog-X.
  //
  // Wrapped in `useCallback` so `schedulePoll` (which references it inside its
  // poll-success switch) doesn't see a fresh identity every render. The deps
  // intentionally exclude `createdKeyId` — we read the ref-mirrored value
  // first, so the callback stays stable across in-flight setState updates.
  const cleanupAndForgetKey = useCallback(async () => {
    const id = createdKeyIdRef.current;
    if (!id) return;
    createdKeyIdRef.current = null;
    if (isMountedRef.current) {
      setCreatedKeyId(null);
    }
    if (!reconnectMode) {
      onKeyCleared();
    }
    if (reconnectMode) return;
    try {
      await api.delete<void>(
        `/keys/${encodeURIComponent(id)}?only_if_pending=true`,
      );
    } catch {
      // Best effort only — the lazy reconciler in the backend will catch
      // any orphan that survives this call.
    }
  }, [onKeyCleared, reconnectMode]);

  // Wrapper around the parent's `onBack` that first cleans up the
  // `pending_auth` placeholder. Named `onBack` so the existing JSX
  // (`onClick={onBack}`) picks it up without further edits.
  function onBack() {
    void cleanupAndForgetKey();
    parentOnBack();
  }

  useEffect(() => {
    if (flowStep !== "show_code" || secondsRemaining <= 0) return;

    countdownTimerRef.current = setInterval(() => {
      if (!isMountedRef.current) return;
      setSecondsRemaining((prev) => {
        if (prev <= 1) {
          if (countdownTimerRef.current) {
            clearInterval(countdownTimerRef.current);
            countdownTimerRef.current = null;
          }
          return 0;
        }
        return prev - 1;
      });
    }, 1000);

    return () => {
      if (countdownTimerRef.current) {
        clearInterval(countdownTimerRef.current);
        countdownTimerRef.current = null;
      }
    };
  }, [flowStep, secondsRemaining]);

  // `schedulePoll` is recursive: while polling, the success handler's
  // "pending" / "slow_down" branches (and the error handler) re-schedule the
  // next poll by calling the same function. React Compiler's
  // `react-hooks/immutability` rule flags a direct self-reference inside the
  // callback body as an access-before-initialization, so we route the
  // recursive calls through a ref that is synced to the current callback
  // after every render. This keeps the existing polling behavior identical
  // while satisfying the linter.
  type SchedulePoll = (
    providerId: string,
    state: string,
    interval: number,
  ) => void;
  const schedulePollRef = useRef<SchedulePoll | null>(null);

  const schedulePoll = useCallback<SchedulePoll>(
    (providerId, state, interval) => {
      if (!isMountedRef.current) return;

      pollTimerRef.current = setTimeout(() => {
        if (!isMountedRef.current) return;

        pollMutation.mutate(
          { providerId, state },
          {
            onSuccess: (data: DeviceCodePollResponse) => {
              if (!isMountedRef.current) return;
              switch (data.status) {
                case "pending":
                  schedulePollRef.current?.(
                    providerId,
                    state,
                    data.interval ?? interval,
                  );
                  break;
                case "slow_down":
                  schedulePollRef.current?.(
                    providerId,
                    state,
                    data.interval ?? interval + 5,
                  );
                  break;
                case "complete":
                  // Suppress unmount cleanup — placeholder is now `active`.
                  authorizationTerminalRef.current = true;
                  announcedAttemptIdRef.current = null;
                  createdKeyIdRef.current = null;
                  setFlowStep("success");
                  break;
                case "expired":
                  // Tear down the placeholder so a "Try Again" mints a fresh
                  // one instead of reusing a row whose `OAuthState` the
                  // backend already deleted (NyxID#706).
                  void cleanupAndForgetKey();
                  setErrorMessage("Authentication expired. Please try again.");
                  setFlowStep("error");
                  break;
                case "denied":
                  void cleanupAndForgetKey();
                  setErrorMessage("Authentication was denied.");
                  setFlowStep("error");
                  break;
              }
            },
            onError: () => {
              if (isMountedRef.current) {
                schedulePollRef.current?.(providerId, state, interval);
              }
            },
          },
        );
      }, interval * 1000);
    },
    // `cleanupAndForgetKey` is wrapped in `useCallback` above with stable
    // deps (`onKeyCleared`), so `schedulePoll` stays stable as long as the
    // parent doesn't swap that prop. Listed here to satisfy
    // react-hooks/exhaustive-deps now that the poll-success switch invokes
    // it (NyxID#706).
    [pollMutation, cleanupAndForgetKey],
  );

  // Keep the ref in sync with the latest `schedulePoll` identity so recursive
  // calls always hit the current callback instance.
  useEffect(() => {
    schedulePollRef.current = schedulePoll;
  }, [schedulePoll]);

  async function handleInitiate() {
    if (!catalogEntry.provider_config_id) {
      setErrorMessage("Provider configuration not available");
      setFlowStep("error");
      return;
    }
    setErrorMessage("");
    setFlowStep("requesting");
    let key: KeyInfo | null = null;
    try {
      key = await ensureKey();
      if (!isMountedRef.current) return;
      setCreatedKeyId(key.id);
      // Only forward scopes for formats that accept them. OpenAI device-code
      // providers reject a `scope` parameter at the backend, so omit the
      // override there entirely. Otherwise send the picker's complete set.
      const scopeOverride =
        catalogEntry.device_code_format === "openai" ||
        catalogEntry.supports_oauth_scopes === false
          ? undefined
          : selectedScopes;
      const response = await initiateMutation.mutateAsync({
        providerId: catalogEntry.provider_config_id,
        scopeOverride,
        // Multi-connection: same rationale as the OAuth step — thread
        // the placeholder id so the device-code completion writes onto
        // THIS `UserApiKey` instead of the legacy `user_provider_tokens`
        // row. Required for `nyxid service add codex` to actually mint
        // a distinct second connection.
        keyId: key.id,
        ...(targetOrgId ? { targetOrgId } : {}),
      });
      if (!isMountedRef.current) return;

      // The provider journey exists only after the initiation request succeeds.
      announceAuthorization(key);

      setUserCode(response.user_code);
      setVerificationUri(response.verification_uri);
      setSecondsRemaining(response.expires_in);
      setFlowStep("show_code");

      schedulePoll(
        catalogEntry.provider_config_id,
        response.state,
        response.interval,
      );
    } catch (error) {
      await cleanupPendingAuthKey(key, { protectExistingKey: reconnectMode });
      if (!reconnectMode) {
        onKeyCleared();
      }
      if (!isMountedRef.current) return;
      if (error instanceof ApiError) {
        setErrorMessage(error.message);
      } else {
        setErrorMessage("Failed to request device code");
      }
      setFlowStep("error");
    }
  }

  function handleCopyCode() {
    void copyToClipboard(userCode).then(() => {
      toast.success(translateUi("Code copied to clipboard"));
    });
  }

  function handleRetry() {
    abortAnnouncedAuthorization();
    if (pollTimerRef.current) {
      clearTimeout(pollTimerRef.current);
      pollTimerRef.current = null;
    }
    if (countdownTimerRef.current) {
      clearInterval(countdownTimerRef.current);
      countdownTimerRef.current = null;
    }
    setUserCode("");
    setVerificationUri("");
    setErrorMessage("");
    setSecondsRemaining(0);
    void handleInitiate();
  }

  function formatTime(seconds: number): string {
    const mins = Math.floor(seconds / 60);
    const secs = seconds % 60;
    return `${String(mins)}:${String(secs).padStart(2, "0")}`;
  }

  if (flowStep === "configure") {
    // OpenAI-format device-code providers (e.g. Codex) do not accept a
    // `scope` parameter -- scopes are baked into the client registration.
    // Hide the scope input for those and show a short note instead, so the
    // user never enters something the backend will reject.
    const supportsAdditionalScopes =
      catalogEntry.device_code_format !== "openai" &&
      catalogEntry.supports_oauth_scopes !== false;

    return (
      <div className="space-y-4">
        <button
          type="button"
          onClick={onBack}
          className="flex items-center gap-1.5 type-row-title text-muted-foreground hover:text-foreground"
        >
          <ArrowLeft className="h-3 w-3" />{translateUi("Back")}</button>

        <StepHeader
          slug={catalogEntry?.slug}
          iconUrl={catalogEntry?.icon_url}
          title={translateUi("{{value1}} to {{value2}}", { value1: reconnectMode ? "Reconnect" : "Connect", value2: catalogEntry.name })}
          description={translateUi("This service uses a device code to authenticate. Click continue to request a code.")}
        />

        {supportsAdditionalScopes ? (
          <UpstreamScopePicker
            catalogSlug={catalogEntry.slug}
            catalog={catalogEntry.scope_catalog ?? []}
            defaultScopes={catalogEntry.default_scopes ?? []}
            value={selectedScopes}
            onChange={setSelectedScopes}
            lockedScopes={lockedScopes}
            grantedScopes={reconnectMode ? grantedScopes : undefined}
            providerName={catalogEntry.name}
            idPrefix="device-scope"
          />
        ) : (
          <p className="text-13 text-muted-foreground">{translateUi("This provider does not accept additional scopes -- they are fixed by the upstream client registration.")}</p>
        )}

        <Button
          variant="primary"
          className="w-full"
          onClick={() => void handleInitiate()}
        >{translateUi("Continue")}</Button>
      </div>
    );
  }

  if (flowStep === "requesting") {
    return (
      <div className="space-y-4">
        <button
          type="button"
          onClick={onBack}
          className="flex items-center gap-1.5 type-row-title text-muted-foreground hover:text-foreground"
        >
          <ArrowLeft className="h-3 w-3" />{translateUi("Back")}</button>
        <StepHeader
          slug={catalogEntry?.slug}
          iconUrl={catalogEntry?.icon_url}
          title={translateUi("{{value1}} to {{value2}}", { value1: reconnectMode ? "Reconnect" : "Connect", value2: catalogEntry.name })}
          description={translateUi("Requesting code from {{value1}}...", { value1: catalogEntry.name })}
        />
        <div className="flex justify-center py-6">
          <Loader2 className="h-8 w-8 animate-spin text-muted-foreground" />
        </div>
      </div>
    );
  }

  if (flowStep === "success") {
    return (
      <div className="space-y-4">
        <StepHeader
          slug={catalogEntry?.slug}
          iconUrl={catalogEntry?.icon_url}
          title={translateUi("{{value1}} connected", { value1: catalogEntry.name })}
          description={translateUi("Your {{value1}} account has been connected successfully.", { value1: catalogEntry.name })}
        />
        <div className="flex justify-center py-4">
          <CheckCircle2 className="h-8 w-8 text-success" />
        </div>
        <Button
          variant="primary"
          className="w-full"
          onClick={() => {
            if (createdKeyId) {
              onComplete(createdKeyId);
            }
          }}
          disabled={!createdKeyId}
        >{translateUi("Done")}</Button>
      </div>
    );
  }

  if (flowStep === "error") {
    return (
      <div className="space-y-4">
        <button
          type="button"
          onClick={onBack}
          className="flex items-center gap-1.5 type-row-title text-muted-foreground hover:text-foreground"
        >
          <ArrowLeft className="h-3 w-3" />{translateUi("Back")}</button>
        <StepHeader
          slug={catalogEntry?.slug}
          iconUrl={catalogEntry?.icon_url}
          title={translateUi("{{value1}} to {{value2}}", { value1: reconnectMode ? "Reconnect" : "Connect", value2: catalogEntry.name })}
          description={translateUi("Something went wrong. Review the error below and try again.")}
        />
        <div className="flex flex-col items-center gap-3 py-4">
          <AlertCircle className="h-8 w-8 text-destructive" />
          <p className="text-14 text-destructive text-center">
            {errorMessage}
          </p>
        </div>
        <div className="flex justify-end gap-2">
          <Button variant="outline" className="flex-1" onClick={onBack}>{translateUi("Cancel")}</Button>
          <Button variant="primary" className="flex-1" onClick={handleRetry}>{translateUi("Try Again")}</Button>
        </div>
      </div>
    );
  }

  // show_code step
  return (
    <div className="space-y-4">
      <button
        type="button"
        onClick={onBack}
        className="flex items-center gap-1.5 type-row-title text-muted-foreground hover:text-foreground"
      >
        <ArrowLeft className="h-3 w-3" />{translateUi("Back")}</button>

      <StepHeader
        slug={catalogEntry?.slug}
        iconUrl={catalogEntry?.icon_url}
        title={translateUi("{{value1}} to {{value2}}", { value1: reconnectMode ? "Reconnect" : "Connect", value2: catalogEntry.name })}
        description={translateUi("Enter this code at {{value1}} to finish authenticating.", { value1: catalogEntry.name })}
      />

      <div className="flex flex-col items-center gap-3 rounded-lg border-2 border-dashed border-primary/30 bg-primary/5 p-6">
        <p className="type-secondary-emphasis uppercase tracking-wider text-muted-foreground">{translateUi("Your code")}</p>
        <div className="flex items-center gap-3">
          <code className="type-metric tracking-[0.3em] font-mono text-primary-text">
            {userCode}
          </code>
          <Button
            type="button"
            variant="ghost"
            onClick={handleCopyCode}
            className="h-8 w-8 p-0"
            title={translateUi("Copy code")}
          >
            <Copy className="h-4 w-4" />
          </Button>
        </div>
      </div>

      <div className="flex justify-center">
        <Button type="button" variant="default" size="lg" asChild>
          <a href={verificationUri} target="_blank" rel="noopener noreferrer">
            <ButtonIcon>
              <ExternalLink className="h-4 w-4" />
            </ButtonIcon>{translateUi("Open ")}{catalogEntry.name}{translateUi(" Authentication")}</a>
        </Button>
      </div>

      <div className="rounded-lg bg-muted p-3 text-14 text-muted-foreground">
        <ol className="list-decimal list-inside space-y-1">
          <li>{translateUi("Click the link above to open the authentication page")}</li>
          <li>{translateUi("Enter the code shown above")}</li>
          <li>{translateUi("Sign in with your account")}</li>
        </ol>
      </div>

      <div className="flex items-center justify-between text-13 text-muted-foreground">
        <div className="flex items-center gap-2">
          <Loader2 className="h-3 w-3 animate-spin" />
          <span>{translateUi("Waiting for authentication...")}</span>
        </div>
        {secondsRemaining > 0 && (
          <span>{translateUi("Expires in ")}{formatTime(secondsRemaining)}</span>
        )}
      </div>
    </div>
  );
}

function OAuthCredentialsStep({
  catalogEntry,
  onBack,
  onComplete,
}: {
  readonly catalogEntry: CatalogEntry;
  readonly onBack: () => void;
  /**
   * Fired after the user enters Custom App credentials. Carries the
   * trimmed plaintext up to the parent so the eventual `POST /keys`
   * for this add can include them as `oauth_client_id` /
   * `oauth_client_secret` (multi-connection BYO write path).
   *
   * Important — this step does NOT call `PUT /providers/{id}/credentials`.
   * That endpoint writes to the single-row-per-`(user, provider)`
   * `user_provider_credentials` table. If a user already has a legacy
   * single-connection (`connection_id: null`) credential for this
   * provider, a PUT here would overwrite its Custom App secret with
   * the new one — silently breaking the legacy connection's refresh
   * path (`oauth_flow::refresh_oauth_token` reads from
   * `user_provider_credentials`). Multi-connection refresh reads BYO
   * directly off the `UserApiKey`, so the legacy table doesn't need
   * to be touched at all for the new add. The legacy PUT endpoint
   * remains available for callers that explicitly want to manage the
   * shared row (admin tooling, the legacy `connect provider` page).
   */
  readonly onComplete: (clientId: string, clientSecret: string) => void;
}) {
  useUiTranslation();
  const [clientId, setClientId] = useState("");
  const [clientSecret, setClientSecret] = useState("");
  const [error, setError] = useState<string | null>(null);

  // A platform-capable entry reaches this form only after the user chooses
  // their own app. Public PKCE keeps the supplied ID without a secret;
  // confidential managed-capable entries require both values so an incomplete
  // custom app never silently falls back to the platform app.
  const publicClient = catalogEntry.provider_type === "oauth2" &&
    catalogEntry.token_endpoint_auth_method === "none" && catalogEntry.supports_pkce === true;
  const requireSecret =
    catalogEntry.provider_type === "oauth2" &&
    !publicClient &&
    !entryNeedsByoCredentials(catalogEntry);

  function handleSave() {
    if (!catalogEntry.provider_config_id) return;
    if (requireSecret && !clientSecret.trim()) {
      setError(
        "This provider needs both the Client ID and Client Secret of your OAuth app — otherwise the connection would silently use NyxID's shared app instead of yours.",
      );
      return;
    }
    setError(null);
    const trimmedId = clientId.trim();
    const trimmedSecret = clientSecret.trim();
    onComplete(trimmedId, trimmedSecret);
  }

  return (
    <div className="space-y-4">
      <button
        type="button"
        onClick={onBack}
        className="flex items-center gap-1.5 type-row-title text-muted-foreground hover:text-foreground"
      >
        <ArrowLeft className="h-3 w-3" />{translateUi("Back")}</button>

      <StepHeader
        slug={catalogEntry?.slug}
        iconUrl={catalogEntry?.icon_url}
        title={translateUi("Setup {{value1}} credentials", { value1: catalogEntry.name })}
        description={translateUi("This service requires your own OAuth app credentials.")}
      />

      {catalogEntry.documentation_url && (
        <a
          href={catalogEntry.documentation_url}
          target="_blank"
          rel="noopener noreferrer"
          className="inline-flex items-center gap-1 type-row-title text-primary-text hover:underline"
        >{translateUi("How to create an OAuth app")}<ExternalLink className="h-3 w-3" />
        </a>
      )}

      {/* Authorization-code OAuth flows redirect through NyxID's
          callback, so the user must register that URL in their provider
          app. Device-code BYO providers reach this same step but never
          use a redirect URI, so skip the callback for them. */}
      {catalogEntry.provider_type === "oauth2" && (
        <OAuthCallbackGuidance slug={catalogEntry.slug} />
      )}

      {error && (
        <div className="rounded-lg bg-destructive/10 p-3 text-14 text-destructive">
          {translateUi(error)}
        </div>
      )}

      <div className="space-y-3">
        <div className="space-y-1.5">
          <Label htmlFor="oauth-client-id">{translateUi("Client ID ")}<span className="text-destructive">*</span>
          </Label>
          <Input
            id="oauth-client-id"
            placeholder={translateUi("Your OAuth app Client ID")}
            value={clientId}
            onChange={(e) => setClientId(e.target.value)}
            autoComplete="off"
          />
        </div>

        {!publicClient && <div className="space-y-1.5">
          <Label htmlFor="oauth-client-secret">{translateUi("Client Secret")}{" "}
            {requireSecret ? <span className="text-destructive">*</span> : null}
          </Label>
          <Input
            id="oauth-client-secret"
            type="password"
            placeholder={
              requireSecret
                ? translateUi("Your OAuth app Client Secret")
                : translateUi("Your OAuth app Client Secret (optional for public clients)")
            }
            value={clientSecret}
            onChange={(e) => setClientSecret(e.target.value)}
            autoComplete="off"
          />
        </div>}
      </div>

      <Button
        variant="primary"
        className="w-full"
        onClick={handleSave}
        disabled={!clientId.trim() || (requireSecret && !clientSecret.trim())}
      >{translateUi("Continue to Authentication")}</Button>
    </div>
  );
}

/**
 * Small owner selector rendered at the top of `AddKeyDialog`. Only surfaces
 * orgs where the caller is an admin (via `OrgScopeSelect`). The selected
 * org id is threaded into the create mutation via `target_org_id`, which
 * writes the resulting UserService under that org so every admin of the
 * org can manage it.
 */
function OwnerPicker({
  value,
  onChange,
}: {
  readonly value: string | null;
  readonly onChange: (orgId: string | null) => void;
}) {
  useUiTranslation();
  const { data: orgs } = useOrgs();
  // Hide the picker entirely when the caller has no admin orgs -- a
  // Personal-only select is noise in that case.
  const hasAdminOrg = (orgs ?? []).some((o) => o.your_role === "admin");
  if (!hasAdminOrg) return null;
  return (
    <div className="rounded-lg border border-border bg-muted/30 px-3 py-2">
      <div className="flex items-center justify-between gap-3">
        <div className="flex items-center gap-2 type-secondary-emphasis text-muted-foreground">
          <Building2 className="h-3.5 w-3.5" />{translateUi("Owner")}</div>
        <div className="w-[220px]">
          <OrgScopeSelect value={value} onChange={onChange} label={translateUi("Owner")} />
        </div>
      </div>
      <p className="mt-1 text-13 text-muted-foreground">{translateUi("Org-owned services are shared with every admin of that organization and can be proxied by its members.")}</p>
    </div>
  );
}

function AccessPolicyPicker({
  checked,
  onChange,
}: {
  readonly checked: boolean;
  readonly onChange: (checked: boolean) => void;
}) {
  useUiTranslation();
  return (
    <div className="rounded-lg border border-border bg-muted/30 px-3 py-2">
      <div className="flex items-center justify-between gap-3">
        <div className="min-w-0">
          <Label htmlFor="add-key-admin-only">{translateUi("Admin-only execution")}</Label>
          <p className="text-13 text-muted-foreground">{translateUi("Restrict this org-owned service to organization admins.")}</p>
        </div>
        <Switch
          id="add-key-admin-only"
          checked={checked}
          onCheckedChange={onChange}
        />
      </div>
    </div>
  );
}

export interface AddKeyDialogCompletion {
  readonly userServiceId: string;
}

export interface AddKeyDialogCustomPrefill {
  readonly name?: string;
  readonly endpointUrl?: string;
  readonly authMethod?: string;
  readonly authKeyName?: string;
}

export function AddKeyDialog({
  open,
  onOpenChange,
  prefillSlug,
  prefillUsePlatformKey,
  prefillIncludeAllCatalog = false,
  prefillNodeId,
  prefillTargetOrgId,
  prefillCustom,
  prefillScopes,
  reconnectKey,
  imageConsent = false,
  onSuccess,
  onAuthorizationPending,
  onAuthorizationAborted,
  launch,
  flow,
  onPopupViewResult,
}: {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  /**
   * When set, the dialog opens with this catalog slug already
   * selected (skips the catalog picker). Used by the cli-pair
   * fallback handoff for auth flavors the remote-pairing path
   * can't finish — without this the user would land on the
   * generic catalog grid and have to hunt for the right entry.
   */
  readonly prefillSlug?: string;
  readonly prefillUsePlatformKey?: boolean;
  /** Action cards use the unfiltered catalog for exact slug resolution. */
  readonly prefillIncludeAllCatalog?: boolean;
  /** Optional routing defaults supplied by an assistant browser action. */
  readonly prefillNodeId?: string;
  readonly prefillTargetOrgId?: string;
  /** Opens the existing custom-endpoint route with every mappable field set. */
  readonly prefillCustom?: AddKeyDialogCustomPrefill;
  /** Additional normalized OAuth scopes supplied by an assistant action. */
  readonly prefillScopes?: readonly string[];
  readonly reconnectKey?: KeyInfo | null;
  readonly imageConsent?: boolean;
  /** Fires only when the user finishes the post-connect success step. */
  readonly onSuccess?: (result: AddKeyDialogCompletion) => void;
  /**
   * Fires as soon as an out-of-band authorization (OAuth / device code) is
   * handed to the provider, with the placeholder key that will settle it.
   *
   * `onSuccess` is not enough on its own for a caller that must survive the
   * dialog: it only fires if the user walks back through Continue and Done.
   * A caller that owns a longer-lived surface (the assistant's connect card)
   * takes this id and watches the key to its terminal status itself, so a
   * dismissed dialog stops meaning a lost outcome.
   */
  readonly onAuthorizationPending?: (attempt: AuthorizationAttempt) => void;
  /** Fires when an announced authorization ends without a server verdict. */
  readonly onAuthorizationAborted?: (attemptId: string) => void;
  /** Assistant chat opts into the managed popup; all other callers stay legacy. */
  readonly launch?: "popup";
  readonly flow?: OAuthFlowKind;
  readonly onPopupViewResult?: (keyId: string) => boolean;
}) {
  useUiTranslation();
  const createKey = useCreateKey();
  const updateKey = useUpdateKey();
  const { data: catalogEntries } = useCatalog({
    includeAll: prefillIncludeAllCatalog,
  });
  const [step, setStep] = useState<WizardStep>("catalog");
  const [usePlatformKey, setUsePlatformKey] = useState(true);
  const [selectedEntry, setSelectedEntry] = useState<CatalogEntry | null>(null);
  const [form, setForm] = useState<FormState>(INITIAL_FORM);
  const [authKey, setAuthKey] = useState<KeyInfo | null>(null);
  const [targetOrgId, setTargetOrgId] = useState<string | null>(null);
  const isReconnect = reconnectKey !== undefined && reconnectKey !== null;
  // Multi-connection BYO: hold the user-typed Custom App credentials
  // from the `oauth_credentials` step so they can ride along on the
  // subsequent `POST /keys`. Without this, the dashboard would only
  // PUT them to the legacy `user_provider_credentials` row — which
  // can hold a single Custom App per (user, provider) — leaving the
  // new `UserApiKey.user_oauth_client_*_encrypted` empty. Refresh
  // would then fail at ~2h because the per-connection refresh path
  // has no client_id to use. See `designs/multi-connection-custom-
  // app-credentials.md` §6.1.
  const [byoOAuthClientId, setByoOAuthClientId] = useState<string | null>(null);
  const [byoOAuthClientSecret, setByoOAuthClientSecret] = useState<
    string | null
  >(null);
  // OAuth client source chosen inline on the routing screen (F5). Only used
  // for entries that offer the choice; defaults to the managed one-click app.
  const [clientSource, setClientSource] = useState<"managed" | "self">(
    "managed",
  );
  // Captured at POST /keys success so the new `verify` step (wave-aha-1
  // A4) can fire its probe and the Done/View-details buttons know where
  // to navigate. Stays null until a successful create.
  const [createdKey, setCreatedKey] = useState<CreatedKey | null>(null);
  // Guards `prefillSlug` against running its auto-select more than
  // once per dialog open. Without this, re-renders would re-select
  // the catalog entry and snap the user back to the routing step
  // if they tried to navigate backwards.
  const appliedPrefillRef = useRef<string | null>(null);

  function resetWizard() {
    setStep("catalog");
    setSelectedEntry(null);
    setForm(INITIAL_FORM);
    setAuthKey(null);
    setTargetOrgId(null);
    setByoOAuthClientId(null);
    setByoOAuthClientSecret(null);
    setClientSource("managed");
    setCreatedKey(null);
    appliedPrefillRef.current = null;
  }

  function handleOpenChange(next: boolean) {
    if (!next) {
      resetWizard();
    }
    onOpenChange(next);
  }

  const handleSelectCatalog = useCallback(
    (
      entry: CatalogEntry,
      routing: {
        readonly nodeId?: string;
        readonly targetOrgId?: string;
      } = {},
    ) => {
      setSelectedEntry(entry);
      setAuthKey(null);
      // Fresh entry → default back to the managed one-click choice so a prior
      // "your own app" selection can't leak into a different provider's flow.
      setClientSource("managed");
      setByoOAuthClientId(null);
      setByoOAuthClientSecret(null);
      setForm({
        ...INITIAL_FORM,
        label: entry.name,
        endpointUrl: entry.requires_gateway_url ? "" : entry.base_url,
        authMethod: entry.auth_method ?? "bearer",
        authKeyName: entry.auth_key_name ?? "Authorization",
        nodeId: entry.auth_method === "ifttt_mcp" ? "" : (routing.nodeId ?? ""),
      });
      if (routing.targetOrgId !== undefined) {
        setTargetOrgId(routing.targetOrgId || null);
      }
      setUsePlatformKey(prefillUsePlatformKey ?? true);
      setStep(
        entry.platform_key?.available && !routing.nodeId
          ? "binding"
          : "routing",
      );
    },
    [prefillUsePlatformKey],
  );

  // Auto-select from `prefillSlug` once the catalog resolves. Only
  // fires on initial open (tracked via `appliedPrefillRef`) so a
  // user who navigates back to the catalog step can pick something
  // else. Silently no-ops if the slug isn't in the catalog — the
  // catalog step will render and the user can pick manually.
  useEffect(() => {
    if (!open || !reconnectKey || !catalogEntries) return;
    if (appliedPrefillRef.current === `reconnect:${reconnectKey.id}`) return;
    const slug = reconnectKey.catalog_service_slug ?? reconnectKey.slug;
    const match = catalogEntries.find((e) => e.slug === slug);
    if (!match) return;
    appliedPrefillRef.current = `reconnect:${reconnectKey.id}`;
    // eslint-disable-next-line react-hooks/set-state-in-effect -- reconnect prefill is guarded by appliedPrefillRef to run once per reconnect key
    setSelectedEntry(match);
    setAuthKey(reconnectKey);
    setTargetOrgId(
      reconnectKey.credential_source?.type === "org" &&
        reconnectKey.credential_source.role === "admin"
        ? reconnectKey.credential_source.org_id
        : null,
    );
    setForm({
      ...INITIAL_FORM,
      label: reconnectKey.label || match.name,
      endpointUrl: reconnectKey.endpoint_url || match.base_url,
      authMethod: reconnectKey.auth_method || match.auth_method || "bearer",
      authKeyName:
        reconnectKey.auth_key_name || match.auth_key_name || "Authorization",
    });
    setStep(match.provider_type === "device_code" ? "device_code" : "oauth");
  }, [open, reconnectKey, catalogEntries]);

  useEffect(() => {
    if (!open || !prefillSlug || !catalogEntries) return;
    if (isReconnect) return;
    if (appliedPrefillRef.current === prefillSlug) return;
    const match = catalogEntries.find((entry) => entry.slug === prefillSlug);
    if (!match) return;
    appliedPrefillRef.current = prefillSlug;
    // eslint-disable-next-line react-hooks/set-state-in-effect -- prefill selection is guarded to run once per slug
    handleSelectCatalog(match, {
      nodeId: prefillNodeId,
      targetOrgId: prefillTargetOrgId,
    });
  }, [
    open,
    prefillSlug,
    prefillNodeId,
    prefillTargetOrgId,
    catalogEntries,
    isReconnect,
    handleSelectCatalog,
  ]);

  useEffect(() => {
    if (!open || !prefillCustom || isReconnect || prefillSlug) return;
    if (appliedPrefillRef.current === "custom-action") return;
    appliedPrefillRef.current = "custom-action";
    const authMethod = prefillCustom.authMethod?.trim() || "bearer";
    // eslint-disable-next-line react-hooks/set-state-in-effect -- action prefill is guarded to run once per dialog open
    setSelectedEntry(null);
    setAuthKey(null);
    setTargetOrgId(prefillTargetOrgId?.trim() || null);
    setForm({
      ...INITIAL_FORM,
      label: prefillCustom.name?.trim() ?? "",
      endpointUrl: prefillCustom.endpointUrl?.trim() ?? "",
      authMethod,
      authKeyName:
        prefillCustom.authKeyName?.trim() ||
        AUTH_METHOD_DEFAULTS[authMethod] ||
        "Authorization",
      nodeId: prefillNodeId?.trim() ?? "",
    });
    setStep("routing");
  }, [
    open,
    prefillCustom,
    prefillNodeId,
    prefillTargetOrgId,
    prefillSlug,
    isReconnect,
  ]);

  async function handlePlatformConnect() {
    if (!selectedEntry) return;
    try {
      const key = await createKey.mutateAsync({ service_slug: selectedEntry.slug, label: form.label.trim() || selectedEntry.name,
        use_platform_key: true, ...(targetOrgId ? { target_org_id: targetOrgId } : {}) });
      setCreatedKey({ id: key.id, slug: key.slug, catalogSlug: selectedEntry.slug, serviceName: selectedEntry.name, completionMode: "credential" });
      setStep("verify");
    } catch (error) { toast.error(translateErrorMessage(error instanceof Error ? error.message : "Failed to connect service")); }
  }

  function handleSelectCustom() {
    setSelectedEntry(null);
    setAuthKey(null);
    setForm(INITIAL_FORM);
    setStep("routing");
  }

  function handleSelectCustomSsh() {
    setSelectedEntry(null);
    setAuthKey(null);
    setForm({
      ...INITIAL_FORM,
      serviceType: "ssh",
      authMethod: "none",
      authKeyName: "",
      sshCertificateAuth: true,
      sshPort: "22",
      sshCertificateTtlMinutes: "30",
    });
    setStep("routing");
  }

  function handleRoutingDirect() {
    if (!selectedEntry) {
      setStep("form");
      return;
    }

    // The managed-vs-self OAuth choice is made inline on the routing screen
    // (F5, merged): for entries offering the choice, `clientSource` decides.
    // Self-managed → the BYO credential form; NyxID-managed → connect (drop
    // any cached BYO creds so the shared client is used). Entries without a
    // choice fall back to their single valid path.
    const useSelfManaged = entryOffersClientSourceChoice(selectedEntry)
      ? clientSource === "self"
      : entryNeedsByoCredentials(selectedEntry);

    if (!useSelfManaged) {
      setByoOAuthClientId(null);
      setByoOAuthClientSecret(null);
    }

    if (
      selectedEntry.provider_type === "oauth2" &&
      selectedEntry.provider_config_id
    ) {
      setStep(useSelfManaged ? "oauth_credentials" : "oauth");
      return;
    }

    if (
      selectedEntry.provider_type === "device_code" &&
      selectedEntry.provider_config_id
    ) {
      setStep(useSelfManaged ? "oauth_credentials" : "device_code");
      return;
    }

    setStep("form");
  }

  function handleRoutingViaNode() {
    setStep("node_setup");
  }

  function handleCredentialsSaved() {
    if (!selectedEntry) return;
    if (selectedEntry.provider_type === "device_code") {
      setStep("device_code");
    } else {
      setStep("oauth");
    }
  }

  function handleFormChange(updates: Partial<FormState>) {
    setAuthKey(null);
    setForm((prev) => ({ ...prev, ...updates }));
  }

  function buildCatalogKeyParams() {
    if (!selectedEntry) {
      throw new Error("Catalog entry is required for this flow");
    }
    const accessParam =
      targetOrgId && form.adminOnly ? { admin_only: true } : {};

    return {
      label: form.label.trim(),
      service_slug: selectedEntry.slug,
      ...(form.endpointUrl.trim()
        ? { endpoint_url: form.endpointUrl.trim() }
        : {}),
      ...(form.authMethod !== (selectedEntry.auth_method ?? "bearer")
        ? { auth_method: form.authMethod }
        : {}),
      ...(form.authKeyName !== (selectedEntry.auth_key_name ?? "Authorization")
        ? { auth_key_name: form.authKeyName }
        : {}),
      ...(form.nodeId.trim() ? { node_id: form.nodeId.trim() } : {}),
      ...(form.openapiSpecUrl.trim()
        ? { openapi_spec_url: form.openapiSpecUrl.trim() }
        : {}),
      ...(targetOrgId ? { target_org_id: targetOrgId } : {}),
      ...accessParam,
      // Multi-connection BYO: include the user-typed Custom App
      // credentials in the same `POST /keys` so the new `UserApiKey`
      // carries its own encrypted copy. Either both halves or
      // neither — the backend rejects an unpaired submission.
      // Captured by `OAuthCredentialsStep` and stored on the parent
      // before this builder runs.
      ...(byoOAuthClientId && (byoOAuthClientSecret || (selectedEntry.token_endpoint_auth_method === "none" && selectedEntry.supports_pkce === true))
        ? {
            oauth_client_id: byoOAuthClientId,
            oauth_client_secret: byoOAuthClientSecret,
          }
        : {}),
    };
  }

  async function ensureAuthKey(): Promise<KeyInfo> {
    if (reconnectKey) {
      if (reconnectKey.credential_missing) {
        const repaired = await updateKey.mutateAsync({
          keyId: reconnectKey.id,
          auth_method:
            reconnectKey.auth_method === "none"
              ? (selectedEntry?.auth_method ?? reconnectKey.auth_method)
              : reconnectKey.auth_method,
        });
        setAuthKey(repaired);
        return repaired;
      }
      // Re-read rather than returning the prop. The caller derives the
      // reconnect freshness baseline (`last_authorized_at`) from whatever
      // this returns, and `reconnectKey` was fetched when the dialog was
      // opened — minutes earlier, in the assistant-card flow. A baseline that
      // old lets an authorization completed in the meantime satisfy the gate.
      // Deliberately not caught: a stale baseline can settle the card as
      // re-authorized on someone else's authorization, so failing the Connect
      // click is the safer outcome.
      const fresh = await api.get<KeyInfo>(
        `/keys/${encodeURIComponent(reconnectKey.id)}`,
      );
      if (
        imageConsent &&
        (!needsImageConsent(fresh) ||
          fresh.api_key_id !== reconnectKey.api_key_id ||
          fresh.connection_id !== reconnectKey.connection_id ||
          fresh.last_authorized_at !== reconnectKey.last_authorized_at)
      ) {
        throw new Error("Connection changed during image consent");
      }
      if (fresh.id !== reconnectKey.id) {
        throw new Error("NyxID returned a different service than requested");
      }
      setAuthKey(fresh);
      return fresh;
    }
    if (authKey) {
      return authKey;
    }

    const key = await createKey.mutateAsync(buildCatalogKeyParams());
    setAuthKey(key);
    return key;
  }

  function handleAuthComplete(keyId: string) {
    if (imageConsent) {
      onSuccess?.({ userServiceId: keyId });
      handleOpenChange(false);
      return;
    }
    // Wave-aha-1 A4 — route OAuth + device-code completions through the
    // same verify step the form-submit path uses, so the user gets a
    // single coherent "this worked" moment regardless of which auth
    // flavour they came through. The `completionMode` distinguishes
    // OAuth/device-code (don't re-probe — the handshake IS the proof)
    // from a typed credential (run the smoke test).
    const completionMode: CreatedKey["completionMode"] =
      step === "device_code"
        ? "device_code"
        : step === "oauth"
          ? "oauth"
          : "credential";
    // For OAuth/device-code flows we don't always have the slug back —
    // `ensureAuthKey` returns the just-created KeyInfo into authKey, so
    // pull from there.
    const slug = authKey?.slug ?? selectedEntry?.slug ?? "";
    // `catalogSlug` drives the ServiceIcon brand-glyph lookup. Repeat
    // connects get suffixed user_service slugs (`-2`, `-3`, …), so
    // prefer the catalog entry's canonical slug and only fall back to
    // the KeyInfo's `catalog_service_slug` when we don't have the
    // catalog entry in scope.
    const catalogSlug =
      selectedEntry?.slug ?? authKey?.catalog_service_slug ?? slug;
    setCreatedKey({
      id: keyId,
      slug,
      catalogSlug,
      serviceName:
        selectedEntry?.name ?? authKey?.label ?? form.label.trim() ?? slug,
      completionMode,
    });
    setStep("verify");
  }

  function handleFormSubmit() {
    const specUrl = form.openapiSpecUrl.trim();
    const orgParam = targetOrgId ? { target_org_id: targetOrgId } : {};
    const accessParam =
      targetOrgId && form.adminOnly ? { admin_only: true } : {};
    const params = selectedEntry
      ? {
          credential: form.credential.trim(),
          label: form.label.trim(),
          service_slug: selectedEntry.slug,
          ...(form.endpointUrl.trim()
            ? { endpoint_url: form.endpointUrl.trim() }
            : {}),
          ...(form.authMethod !== (selectedEntry.auth_method ?? "bearer")
            ? { auth_method: form.authMethod }
            : {}),
          ...(form.authKeyName !==
          (selectedEntry.auth_key_name ?? "Authorization")
            ? { auth_key_name: form.authKeyName }
            : {}),
          ...(specUrl ? { openapi_spec_url: specUrl } : {}),
          ...orgParam,
          ...accessParam,
        }
      : {
          credential: form.credential.trim(),
          label: form.label.trim(),
          endpoint_url: form.endpointUrl.trim(),
          auth_method: form.authMethod,
          auth_key_name: form.authKeyName,
          ...(specUrl ? { openapi_spec_url: specUrl } : {}),
          ...orgParam,
          ...accessParam,
        };

    createKey.mutate(params, {
      onSuccess: (key) => {
        // Wave-aha-1 A4: don't close + navigate immediately. Stash the new
        // key + slug and transition to the inline `verify` step so the
        // user sees their first 200 (or a precise diagnosis) right here
        // instead of having to hunt for it on /keys/{id}.
        setCreatedKey({
          id: key.id,
          slug: key.slug,
          catalogSlug:
            selectedEntry?.slug ?? key.catalog_service_slug ?? key.slug,
          // Prefer the catalog entry's display name (e.g. "OpenAI"); fall
          // through to the user-typed form label, the API response label,
          // and finally the slug so we never end up with an "undefined
          // connected" header.
          serviceName:
            selectedEntry?.name ?? form.label.trim() ?? key.label ?? key.slug,
          completionMode: pickCompletionMode(selectedEntry, form.authMethod),
        });
        setStep("verify");
      },
      onError: (err) => {
        const message =
          err instanceof ApiError ? err.message : "Failed to create key";
        toast.error(translateErrorMessage(message));
      },
    });
  }

  function handleNodeSetupSubmit() {
    // Node routing: create the service directly. No OAuth/credentials needed --
    // the node agent handles auth locally via `nyxid node credentials setup`.
    const isSshCustom = !selectedEntry && form.serviceType === "ssh";
    const orgParam = targetOrgId ? { target_org_id: targetOrgId } : {};
    const accessParam =
      targetOrgId && form.adminOnly ? { admin_only: true } : {};
    const params = selectedEntry
      ? {
          label: form.label.trim(),
          service_slug: selectedEntry.slug,
          node_id: form.nodeId,
          service_type: selectedEntry.service_type,
          ...orgParam,
          ...accessParam,
        }
      : isSshCustom
        ? {
            label: form.label.trim(),
            node_id: form.nodeId,
            service_type: "ssh" as const,
            ssh_host: form.sshHost.trim(),
            ssh_port: Number(form.sshPort.trim()),
            ssh_certificate_auth: form.sshCertificateAuth,
            ssh_principals: form.sshPrincipals.trim(),
            ssh_certificate_ttl_minutes: Number(
              form.sshCertificateTtlMinutes.trim(),
            ),
            ...orgParam,
            ...accessParam,
          }
        : {
            label: form.label.trim(),
            endpoint_url: form.endpointUrl.trim() || undefined,
            auth_method: form.authMethod,
            auth_key_name: form.authKeyName,
            node_id: form.nodeId,
            service_type: form.serviceType,
            ...(form.openapiSpecUrl.trim()
              ? { openapi_spec_url: form.openapiSpecUrl.trim() }
              : {}),
            ...orgParam,
            ...accessParam,
          };

    createKey.mutate(params, {
      onSuccess: (key) => {
        // Wave-aha-1 A4: stay in the dialog and run the inline verify
        // step. Node-routed services often won't return 200 until the
        // node agent is online, so the verify step's failure copy
        // explicitly calls that out below.
        setCreatedKey({
          id: key.id,
          slug: key.slug,
          catalogSlug:
            selectedEntry?.slug ?? key.catalog_service_slug ?? key.slug,
          serviceName:
            selectedEntry?.name ?? form.label.trim() ?? key.label ?? key.slug,
          completionMode: pickCompletionMode(selectedEntry, form.authMethod),
        });
        setStep("verify");
      },
      onError: (err) => {
        const message =
          err instanceof ApiError ? err.message : "Failed to create service";
        toast.error(translateErrorMessage(message));
      },
    });
  }

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent>
        {/* No DialogHeader here on purpose: each step body renders its own
            <StepHeader>, which owns the real DialogTitle/DialogDescription.
            That keeps the title visually attached to the content it
            introduces instead of sitting above it across DialogContent's
            gap-4, and leaves exactly one heading in the a11y tree. */}
        {step === "catalog" && (
          <StepHeader
            title={isReconnect ? translateUi("Reconnect Service") : translateUi("Add AI Service")}
            description={
              isReconnect
                ? translateUi("Restart authentication for this existing service.")
                : translateUi("Pick from the catalog or create a custom endpoint.")
            }
          />
        )}
        {step === "catalog" && (
          <OwnerPicker value={targetOrgId} onChange={setTargetOrgId} />
        )}
        {step === "catalog" && targetOrgId && (
          <AccessPolicyPicker
            checked={form.adminOnly}
            onChange={(adminOnly) => handleFormChange({ adminOnly })}
          />
        )}

        {step === "catalog" && (
          <CatalogGrid
            onSelect={handleSelectCatalog}
            onCustom={handleSelectCustom}
            onCustomSsh={handleSelectCustomSsh}
          />
        )}

        {step === "binding" && selectedEntry && (
          <div className="space-y-4 p-5">
            <CredentialBindingChoice value={usePlatformKey} onChange={setUsePlatformKey} platformPrice={selectedEntry.platform_key?.pricing} byokPrice={selectedEntry.byok_pricing} legacyBillable={selectedEntry.billing?.platform_billable} resaleBillable={selectedEntry.billing?.resale_billable} disabled={createKey.isPending} />
            <div className="flex justify-end gap-2">
              <Button onClick={() => setStep("catalog")}>{translateUi("Back")}</Button>
              <Button variant="primary" isLoading={createKey.isPending} onClick={() => usePlatformKey ? void handlePlatformConnect() : setStep("routing")}>{usePlatformKey ? translateUi("Connect") : translateUi("Continue")}</Button>
            </div>
          </div>
        )}
        {step === "routing" && (
          <RoutingStep
            catalogEntry={selectedEntry}
            form={form}
            onChange={handleFormChange}
            onDirect={handleRoutingDirect}
            onViaNode={handleRoutingViaNode}
            onBack={() => setStep("catalog")}
            isSshOnly={
              selectedEntry?.service_type === "ssh" ||
              form.serviceType === "ssh"
            }
            clientSource={clientSource}
            onClientSourceChange={setClientSource}
          />
        )}

        {step === "form" && (
          <KeyForm
            catalogEntry={selectedEntry}
            form={form}
            onChange={handleFormChange}
            onSubmit={handleFormSubmit}
            onBack={() => setStep("routing")}
            isPending={createKey.isPending}
          />
        )}

        {step === "node_setup" && (
          <NodeSetupStep
            catalogEntry={selectedEntry}
            form={form}
            onChange={handleFormChange}
            onSubmit={handleNodeSetupSubmit}
            onBack={() => setStep("routing")}
            isPending={createKey.isPending}
          />
        )}

        {step === "oauth_credentials" && selectedEntry && (
          <OAuthCredentialsStep
            catalogEntry={selectedEntry}
            onBack={() => {
              // The OAuth-client choice lives on the routing screen now, so
              // Back returns there. Clear any typed BYO values so re-picking
              // managed is clean.
              setByoOAuthClientId(null);
              setByoOAuthClientSecret(null);
              setStep("routing");
            }}
            onComplete={(clientId, clientSecret) => {
              // Multi-connection: cache the user-typed Custom App
              // credentials on the parent so the eventual `POST /keys`
              // for this add can include them as `oauth_client_id` /
              // `oauth_client_secret`. `OAuthCredentialsStep` itself
              // intentionally does NOT call
              // `PUT /providers/{id}/credentials` (see the doc on the
              // `onComplete` prop at line 1798) — that legacy endpoint
              // writes to the single-row-per-`(user, provider)`
              // `user_provider_credentials` table, so PUT-ing from a
              // new BYO add would silently overwrite any pre-existing
              // single-connection user's Custom App secret. Refresh
              // for multi-connection keys reads BYO straight off the
              // `UserApiKey`, so the legacy table is left untouched.
              setByoOAuthClientId(clientId);
              setByoOAuthClientSecret(clientSecret);
              handleCredentialsSaved();
            }}
          />
        )}

        {step === "oauth" && selectedEntry && (
          <OAuthStep
            catalogEntry={selectedEntry}
            ensureKey={ensureAuthKey}
            onKeyCleared={() => setAuthKey(null)}
            onComplete={handleAuthComplete}
            onAuthorizationPending={onAuthorizationPending}
            onAuthorizationAborted={onAuthorizationAborted}
            targetOrgId={targetOrgId}
            reconnectMode={isReconnect}
            grantedScopes={
              isReconnect ? (reconnectKey?.granted_scopes ?? []) : []
            }
            lockedScopes={
              isReconnect && selectedEntry.scope_removal === "unsupported"
                ? (reconnectKey?.granted_scopes ?? [])
                : []
            }
            prefillScopes={prefillScopes}
            platformScopeAllowlist={
              // Gate scope pills only when this connection rides the shared
              // platform app: managed path (not switched to BYO), fresh add.
              !isReconnect &&
              !entryNeedsByoCredentials(selectedEntry) &&
              byoOAuthClientId === null
                ? (selectedEntry.platform_scope_allowlist ?? null)
                : null
            }
            imageConsentKey={imageConsent ? reconnectKey : null}
            launch={imageConsent ? "popup" : launch}
            flow={imageConsent ? "cc" : flow}
            onPopupViewResult={onPopupViewResult}
            onPopupDismiss={() => handleOpenChange(false)}
            onBack={() => {
              if (isReconnect) {
                handleOpenChange(false);
                return;
              }
              // Self-managed (BYO creds cached) → back to the credential form.
              if (byoOAuthClientId !== null) {
                setStep("oauth_credentials");
                return;
              }
              // Managed / node → back to the (merged) routing screen.
              setStep(form.nodeId.trim() ? "node_setup" : "routing");
            }}
          />
        )}

        {step === "device_code" && selectedEntry && (
          <DeviceCodeStep
            catalogEntry={selectedEntry}
            ensureKey={ensureAuthKey}
            onKeyCleared={() => setAuthKey(null)}
            targetOrgId={targetOrgId}
            reconnectMode={isReconnect}
            grantedScopes={
              isReconnect ? (reconnectKey?.granted_scopes ?? []) : []
            }
            lockedScopes={
              isReconnect && selectedEntry.scope_removal === "unsupported"
                ? (reconnectKey?.granted_scopes ?? [])
                : []
            }
            prefillScopes={prefillScopes}
            onBack={() => {
              if (isReconnect) {
                handleOpenChange(false);
                return;
              }
              if (byoOAuthClientId !== null) {
                setStep("oauth_credentials");
                return;
              }
              setStep(form.nodeId.trim() ? "node_setup" : "routing");
            }}
            onComplete={handleAuthComplete}
            onAuthorizationPending={onAuthorizationPending}
            onAuthorizationAborted={onAuthorizationAborted}
          />
        )}

        {step === "verify" && createdKey && (
          <ConnectVerifyStep
            createdKey={createdKey}
            nodeId={form.nodeId.trim() || null}
            onDone={() => {
              onSuccess?.({ userServiceId: createdKey.id });
              handleOpenChange(false);
            }}
          />
        )}
      </DialogContent>
    </Dialog>
  );
}
