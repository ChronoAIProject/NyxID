import { ServicePricing } from "@/components/services/service-pricing";
import { SshTerminalAction } from "@/components/dashboard/ssh-terminal-action";
import { useCatalogSshTerminalAvailability } from "@/hooks/use-catalog-ssh-terminal-availability";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useAuthStore } from "@/stores/auth-store";
import { ToolManagerEditor } from "@/components/services/tool-manager-editor";
import { canWriteTool } from "@/types/api";
import {
  changedFields,
  describeChanges,
  hasFieldConflicts,
} from "@/lib/form-changes";
import { useChangeReview } from "@/components/shared/change-review-dialog";
import { StaleFormNotice } from "@/components/shared/stale-form-notice";
import { useState } from "react";
import { useNavigate, useParams } from "@tanstack/react-router";
import { zodResolver } from "@hookform/resolvers/zod";
import {
  useService,
  useDeleteService,
  useTestSshConnection,
} from "@/hooks/use-services";
import {
  useAnonymousEndpoints,
  useCreateAnonymousEndpoint,
  useDeleteAnonymousEndpoint,
  useUpdateAnonymousEndpoint,
} from "@/hooks/use-anonymous-endpoints";
import { usePushNodeCredential } from "@/hooks/use-nodes";
import {
  isOidcService,
  isConnectable,
  getAuthTypeLabel,
  SERVICE_CATEGORY_LABELS,
  SERVICE_TYPE_LABELS,
} from "@/lib/constants";
import {
  SSH_AUTH_MODE_LABELS,
  getSshAuthModeBadgeVariant,
  inferSshAuthMode,
} from "@/lib/ssh-auth-mode";
import { formatDate } from "@/lib/utils";
import { buildStandaloneCredentialAcceptUrl } from "@/lib/credential-accept-url";
import { PageHeader } from "@/components/shared/page-header";
import { useBreadcrumbLabel } from "@/components/layout/dashboard-layout";
import { DetailSection } from "@/components/shared/detail-section";
import { OwnershipTransferCard } from "@/components/shared/ownership-transfer-card";
import { DetailRow } from "@/components/shared/detail-row";
import { CopyableField } from "@/components/shared/copyable-field";
import { DefaultHeadersEditor } from "@/components/shared/default-headers-editor";
import { OidcCredentialsSection } from "@/components/dashboard/oidc-credentials-section";
import { EndpointList } from "@/components/dashboard/endpoint-list";
import { ServiceIcon } from "@/components/service-icon";
import { McpConnectionInfo } from "@/components/dashboard/mcp-connection-info";
import { SshServiceInstructions } from "@/components/dashboard/ssh-service-instructions";
import { ServiceRequirementsView } from "@/components/dashboard/service-requirements-editor";
import { RoutingSection } from "@/components/dashboard/routing-section";
import { IdentityResyncSection } from "@/components/dashboard/identity-resync-section";
import { useMyProviderTokens, useProvider } from "@/hooks/use-providers";
import { useDeveloperApps } from "@/hooks/use-developer-apps";
import { Separator } from "@/components/ui/separator";
import { Skeleton } from "@/components/ui/skeleton";
import { Button, ButtonIcon } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Badge } from "@/components/ui/badge";
import { Switch } from "@/components/ui/switch";
import { ErrorBanner } from "@/components/shared/error-banner";
import { ApiError } from "@/lib/api-client";
import {
  Pencil,
  Trash2,
  Router,
  ExternalLink,
  Send,
  Plus,
  Globe2,
  AlertTriangle,
} from "lucide-react";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  pushNodeCredentialSchema,
  type PushNodeCredentialFormData,
  type PushNodeCredentialFormInput,
} from "@/schemas/nodes";
import {
  useAppForm,
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
} from "@/components/ui/form";
import {
  anonymousEndpointCreateSchema,
  isWideOpenAnonymousPattern,
  type AnonymousEndpointRuleFormData,
  type AnonymousEndpointRuleFormInput,
  anonymousEndpointUpdateSchema,
} from "@/schemas/anonymous-endpoints";
import type { NodePendingCredentialInjectionMethod } from "@/types/nodes";
import type { AnonymousEndpointRule } from "@/types/api";
import { toast } from "sonner";

const PROPAGATION_MODE_LABELS: Readonly<Record<string, string>> = {
  get none() { return translateUi("None"); },
  get headers() { return translateUi("Headers (X-NyxID-*)"); },
  get jwt() { return translateUi("Signed JWT"); },
  get both() { return translateUi("Headers + JWT"); },
};

export function ServiceDetailPage() {
  useUiTranslation();
  const user = useAuthStore((state) => state.user);
  const { serviceId } = useParams({ strict: false }) as { serviceId: string };
  const navigate = useNavigate();
  const serviceQuery = useService(serviceId);
  const { availability: terminalAvailability } = useCatalogSshTerminalAvailability(serviceQuery);
  const { data: service, isPending, error, refetch } = serviceQuery;
  const { data: provider } = useProvider(
    service?.offering_kind !== "tool" ? (service?.provider_config_id ?? "") : "",
  );
  const deleteMutation = useDeleteService();
  const testSshMutation = useTestSshConnection();
  const { data: tokens } = useMyProviderTokens();
  const { data: appsData } = useDeveloperApps();

  useBreadcrumbLabel(service?.name);

  async function handleDelete() {
    if (!service) return;
    try {
      await deleteMutation.mutateAsync(service.id);
      toast.success(translateUi("Service deleted successfully"));
      void navigate({ to: "/services" });
    } catch {
      toast.error(translateErrorMessage("Failed to delete service"));
    }
  }

  async function handleTestSshConnection() {
    if (!service?.ssh_config) return;
    const principal = service.ssh_config.allowed_principals[0];
    if (!principal) {
      toast.error(translateErrorMessage("No SSH principal is configured for this service"));
      return;
    }
    try {
      await testSshMutation.mutateAsync({ serviceId: service.id, principal });
      toast.success(translateUi("SSH connection test completed"));
    } catch (err) {
      const message = err instanceof Error ? err.message : "SSH test failed";
      toast.error(translateErrorMessage(message));
    }
  }

  if (isPending) {
    return (
      <div className="space-y-6">
        <Skeleton className="h-10 w-64" />
        <Skeleton className="h-64 w-full" />
        <Skeleton className="h-48 w-full" />
      </div>
    );
  }

  if (error || !service) {
    const notFound = error instanceof ApiError && error.status === 404;
    return (
      <div className="space-y-8">
        <PageHeader title={notFound ? translateUi("Service Not Found") : translateUi("Service details unavailable")} />
        <ErrorBanner
          message={
            error instanceof ApiError
              ? error.message
              : translateUi("Failed to load services. Please try again.")
          }
          onRetry={refetch}
        />
      </div>
    );
  }

  const oidc = isOidcService(service);
  const isSshService = service.service_type === "ssh";
  const sshAuthMode = inferSshAuthMode(
    service.ssh_config?.ssh_auth_mode,
    service.ssh_config?.certificate_auth_enabled,
  );

  if (service.offering_kind === "tool" && !user?.is_admin) {
    return canWriteTool(user, service) ? (
      <div className="space-y-6">
        <ToolManagerEditor service={service} />
        <ServicePricing service={service} />
      </div>
    ) : (
      <div className="space-y-6">
        <PageHeader
          title={service.name}
          description={service.description ?? undefined}
        />
        <ServicePricing service={service} />
        <EndpointList
          serviceId={service.id}
          service={service}
          canWrite={false}
          hasApiSpecUrl={!!service.openapi_spec_url}
        />
      </div>
    );
  }
  return (
    <div className="space-y-8">
      <PageHeader
        title={service.name}
        description={service.description ?? undefined}
        leading={
          <ServiceIcon
            slug={service.slug}
            iconUrl={service.icon_url || provider?.icon_url}
            size="md"
          />
        }
        actions={
          <>
            {isSshService && (
              <SshTerminalAction
                availability={terminalAvailability}
                onLaunch={() =>
                  void navigate({
                    to: "/ssh/$serviceId/terminal",
                    params: { serviceId },
                    search: {
                      principal: terminalAvailability.status === "available"
                        ? terminalAvailability.principal
                        : undefined,
                    },
                  })
                }
              />
            )}
            <Button
              variant="outline"
              className="text-text-tertiary hover:text-muted-foreground"
              onClick={() =>
                void navigate({
                  to: "/services/$serviceId/edit",
                  params: { serviceId },
                })
              }
            >
              <ButtonIcon>
                <Pencil className="h-3 w-3" />
              </ButtonIcon>{translateUi("Edit")}</Button>
            <Button
              variant="destructive"
              onClick={() => void handleDelete()}
              isLoading={deleteMutation.isPending}
            >
              <ButtonIcon variant="destructive">
                <Trash2 className="h-3 w-3 text-destructive" />
              </ButtonIcon>{translateUi("Delete")}</Button>
          </>
        }
      />

      <DetailSection title={translateUi("General")}>
        <DetailRow label={translateUi("Slug")} value={service.slug} />
        <DetailRow
          label={translateUi("Service Type")}
          value={
            SERVICE_TYPE_LABELS[service.service_type] ?? service.service_type
          }
          badge
        />
        <DetailRow
          label={translateUi("Category")}
          value={
            SERVICE_CATEGORY_LABELS[service.service_category] ??
            service.service_category
          }
          badge
        />
        <DetailRow
          label={translateUi("Visibility")}
          value={
            service.visibility === "private"
              ? "Private (only visible to you)"
              : "Public"
          }
          badge
          badgeVariant={
            service.visibility === "private" ? "secondary" : "secondary"
          }
        />
        {service.developer_app_ids && service.developer_app_ids.length > 0 && (
          <div className="space-y-1 py-2">
            <p className="text-14 text-muted-foreground">{translateUi("Developer App Scoping")}</p>
            <div className="flex flex-wrap gap-1.5">
              {service.developer_app_ids.map((appId) => {
                const app = appsData?.clients?.find((c) => c.id === appId);
                return (
                  <Badge key={appId} variant="secondary">
                    {app?.client_name ?? appId}
                  </Badge>
                );
              })}
            </div>
            <p className="text-13 text-muted-foreground">{translateUi("Users who consent to these apps will have this service auto-provisioned.")}</p>
          </div>
        )}
        {!isSshService && (
          <>
            <DetailRow label={translateUi("Base URL")} value={service.base_url} copyable />
            <DetailRow
              label={translateUi("Auth Type")}
              value={getAuthTypeLabel(service)}
              badge
            />
          </>
        )}
        <DetailRow
          label={translateUi("Status")}
          value={service.is_active ? "Active" : "Inactive"}
          badge
          badgeVariant={service.is_active ? "success" : "secondary"}
        />
        <DetailRow label={translateUi("Created")} value={formatDate(service.created_at)} />
        <DetailRow label={translateUi("Updated")} value={formatDate(service.updated_at)} />
      </DetailSection>

      <ServicePricing service={service} />

      {/*
        Issue #416: Your Routing — viewer-scoped node binding for this
        catalog row. Mirrors the section on /keys/$id so admins can
        manage routing on whichever surface they happen to be on,
        rather than tunneling through "go look in AI Services".
      */}
      <Separator />
      <YourRoutingSection
        service={service}
        onBindClick={() =>
          void navigate({
            to: "/keys",
            search: { tab: "services", slug: service.slug },
          })
        }
      />

      {!isSshService && service.your_binding_count === 1 && service.node_id && (
        <>
          <Separator />
          <ServiceCredentialPushSection service={service} />
        </>
      )}

      {isSshService ? (
        <>
          <Separator />
          <DetailSection title={translateUi("SSH Configuration")}>
            {service.ssh_config ? (
              <>
                <DetailRow
                  label={translateUi("Target")}
                  value={`${service.ssh_config.host}:${String(service.ssh_config.port)}`}
                  copyable
                />
                <DetailRow
                  label={translateUi("SSH Auth Mode")}
                  value={SSH_AUTH_MODE_LABELS[sshAuthMode] ?? "Proxy Only"}
                  badge
                  badgeVariant={getSshAuthModeBadgeVariant(sshAuthMode)}
                />
                <DetailRow
                  label={translateUi("Certificate Auth")}
                  value={
                    service.ssh_config.certificate_auth_enabled
                      ? "Enabled"
                      : "Transport only"
                  }
                  badge
                  badgeVariant={
                    service.ssh_config.certificate_auth_enabled
                      ? "success"
                      : "secondary"
                  }
                />
                {service.ssh_config.certificate_auth_enabled && (
                  <>
                    <DetailRow
                      label={translateUi("Certificate TTL")}
                      value={`${String(service.ssh_config.certificate_ttl_minutes)} minutes`}
                    />
                  </>
                )}
                <DetailRow
                  label={translateUi("Allowed Principals")}
                  value={service.ssh_config.allowed_principals.join(", ")}
                  copyable
                />
                {service.ssh_config.ca_public_key && (
                  <CopyableField
                    label={translateUi("SSH CA Public Key")}
                    value={service.ssh_config.ca_public_key}
                  />
                )}
                {(service.ssh_config.ssh_auth_mode ?? "proxy_only") ===
                  "node_key" && (
                  <div className="py-2">
                    <Button
                      variant="outline"
                      size="sm"
                      onClick={() => void handleTestSshConnection()}
                      isLoading={testSshMutation.isPending}
                    >{translateUi("Test Connection")}</Button>
                  </div>
                )}
              </>
            ) : (
              <p className="text-14 text-muted-foreground">{translateUi("SSH configuration is missing for this service.")}</p>
            )}
          </DetailSection>

          {service.ssh_config && (
            <>
              <Separator />
              <DetailSection title={translateUi("Connection Instructions")}>
                <SshServiceInstructions
                  serviceId={service.id}
                  serviceSlug={service.slug}
                  sshConfig={service.ssh_config}
                />
              </DetailSection>
            </>
          )}
        </>
      ) : (
        <>
          {oidc && (
            <>
              <Separator />
              <DetailSection title={translateUi("OIDC Configuration")}>
                <OidcCredentialsSection
                  serviceId={service.id}
                  oauthClientId={service.oauth_client_id}
                />
              </DetailSection>
            </>
          )}

          {isConnectable(service) && !oidc && (
            <>
              <Separator />
              <DetailSection title={translateUi("API Endpoints")}>
                <EndpointList
                  service={service}
                  serviceId={service.id}
                  hasApiSpecUrl={
                    (service.openapi_spec_url ?? service.api_spec_url) !==
                      null &&
                    (service.openapi_spec_url ?? service.api_spec_url) !==
                      undefined
                  }
                />
              </DetailSection>

              <Separator />
              <DetailSection title={translateUi("MCP Connection")}>
                <McpConnectionInfo />
              </DetailSection>
            </>
          )}

          {service.identity_propagation_mode &&
            service.identity_propagation_mode !== "none" && (
              <>
                <Separator />
                <DetailSection title={translateUi("Identity Propagation")}>
                  <DetailRow
                    label={translateUi("Mode")}
                    value={
                      PROPAGATION_MODE_LABELS[
                        service.identity_propagation_mode
                      ] ?? service.identity_propagation_mode
                    }
                    badge
                  />
                  {service.identity_include_user_id && (
                    <DetailRow
                      label={translateUi("User ID")}
                      value="Included"
                      badge
                      badgeVariant="success"
                    />
                  )}
                  {service.identity_include_email && (
                    <DetailRow
                      label={translateUi("Email")}
                      value="Included"
                      badge
                      badgeVariant="success"
                    />
                  )}
                  {service.identity_include_name && (
                    <DetailRow
                      label={translateUi("Display Name")}
                      value="Included"
                      badge
                      badgeVariant="success"
                    />
                  )}
                  {service.identity_jwt_audience && (
                    <DetailRow
                      label={translateUi("JWT Audience")}
                      value={service.identity_jwt_audience}
                    />
                  )}
                </DetailSection>
              </>
            )}

          {service.forward_access_token && (
            <>
              <Separator />
              <DetailSection title={translateUi("Forward Access Token")}>
                <DetailRow
                  label={translateUi("Status")}
                  value="Enabled"
                  badge
                  badgeVariant="success"
                />
              </DetailSection>
            </>
          )}

          {service.inject_delegation_token && (
            <>
              <Separator />
              <DetailSection title={translateUi("Delegation Token Injection")}>
                <DetailRow
                  label={translateUi("Status")}
                  value="Enabled"
                  badge
                  badgeVariant="success"
                />
                <DetailRow
                  label={translateUi("Token Scope")}
                  value={service.delegation_token_scope || "llm:proxy"}
                />
              </DetailSection>
            </>
          )}

          <IdentityResyncSection service={service} />

          {(service.homepage_url ||
            service.repository_url ||
            service.issues_url ||
            service.examples_url ||
            service.auth_notes ||
            service.known_limitations ||
            (service.required_permissions &&
              service.required_permissions.length > 0) ||
            (service.recommended_skills &&
              service.recommended_skills.length > 0) ||
            service.capabilities) && (
            <>
              <Separator />
              <DetailSection title={translateUi("Service Metadata")}>
                {service.homepage_url && (
                  <DetailRow
                    label={translateUi("Homepage")}
                    value={service.homepage_url}
                    copyable
                  />
                )}
                {service.repository_url && (
                  <DetailRow
                    label={translateUi("Repository")}
                    value={service.repository_url}
                    copyable
                  />
                )}
                {service.issues_url && (
                  <DetailRow
                    label={translateUi("Issues")}
                    value={service.issues_url}
                    copyable
                  />
                )}
                {service.examples_url && (
                  <DetailRow
                    label={translateUi("Skills & Examples")}
                    value={service.examples_url}
                    copyable
                  />
                )}
                {service.auth_notes && (
                  <DetailRow label={translateUi("Auth Notes")} value={service.auth_notes} />
                )}
                {service.known_limitations && (
                  <DetailRow
                    label={translateUi("Known Limitations")}
                    value={service.known_limitations}
                  />
                )}
                {service.required_permissions &&
                  service.required_permissions.length > 0 && (
                    <DetailRow
                      label={translateUi("Required Permissions")}
                      value={service.required_permissions.join(", ")}
                    />
                  )}
                {service.recommended_skills &&
                  service.recommended_skills.length > 0 && (
                    <DetailRow
                      label={translateUi("Recommended Skills")}
                      value={service.recommended_skills.join(", ")}
                    />
                  )}
                {service.capabilities && (
                  <div className="space-y-1 py-2">
                    <p className="text-14 text-muted-foreground">{translateUi("Capabilities")}</p>
                    <div className="flex flex-wrap gap-1.5">
                      {Object.entries(service.capabilities)
                        .filter(([, v]) => v === true)
                        .map(([k]) => (
                          <Badge key={k} variant="secondary">
                            {k.replace(/^supports_/, "").replaceAll("_", " ")}
                          </Badge>
                        ))}
                      {Object.entries(service.capabilities).every(
                        ([, v]) => v !== true,
                      ) && (
                        <span className="text-13 text-muted-foreground">{translateUi("None configured")}</span>
                      )}
                    </div>
                  </div>
                )}
              </DetailSection>
            </>
          )}

          <Separator />
          <DetailSection title={translateUi("Default request headers")}>
            {service.default_request_headers &&
            service.default_request_headers.length > 0 ? (
              <div className="space-y-2 p-4">
                <p className="text-13 text-muted-foreground">{translateUi("Injected on every proxied request. Non-overridable entries replace caller-supplied values; overridable ones yield to them.")}</p>
                <DefaultHeadersEditor
                  value={service.default_request_headers.map((h) => ({ ...h }))}
                  onChange={() => {
                    /* read-only */
                  }}
                  readOnly
                />
              </div>
            ) : (
              <div className="m-4 rounded-lg bg-overlay px-4 py-3 text-14 text-muted-foreground">{translateUi("No default headers configured for this service.")}</div>
            )}
          </DetailSection>

          <Separator />
          <AnonymousEndpointsSection key={service.id} serviceId={service.id} />

          <Separator />
          <DetailSection title={translateUi("Provider Requirements")}>
            <ServiceRequirementsView
              serviceId={service.id}
              userTokenProviderIds={
                tokens ? new Set(tokens.map((t) => t.provider_id)) : undefined
              }
            />
          </DetailSection>
        </>
      )}
      {service.is_active && (
        <OwnershipTransferCard
          kind="service"
          resource={{
            id: service.id,
            name: service.name,
            owner_user_id: service.owner_user_id ?? service.created_by,
            slug: service.slug,
            platform: null,
          }}
        />
      )}
    </div>
  );
}

function injectionMethodForService(
  service: Pick<
    import("@/types/api").DownstreamService,
    "auth_method" | "auth_type"
  >,
): NodePendingCredentialInjectionMethod {
  if (service.auth_method === "query" || service.auth_type === "query") {
    return "query-param";
  }
  if (service.auth_method === "ifttt_webhook") return "ifttt-webhook";
  if (
    service.auth_method === "path" ||
    service.auth_method === "path-prefix" ||
    service.auth_type === "path"
  ) {
    return "path-prefix";
  }
  return "header";
}

function defaultFieldName(
  method: NodePendingCredentialInjectionMethod,
  authKeyName: string | null | undefined,
): string {
  if (method === "ifttt-webhook") return "key";
  if (authKeyName?.trim()) return authKeyName;
  if (method === "query-param") return "api_key";
  if (method === "path-prefix") return "api";
  return "Authorization";
}

function ServiceCredentialPushSection({
  service,
}: {
  readonly service: import("@/types/api").DownstreamService;
}) {
  useUiTranslation();
  const nodeId = service.node_id ?? "";
  const pushCredentialMutation = usePushNodeCredential(nodeId);
  const initialMethod = injectionMethodForService(service);
  const form = useAppForm<
    PushNodeCredentialFormInput,
    unknown,
    PushNodeCredentialFormData
  >({
    resolver: zodResolver(pushNodeCredentialSchema),
    defaultValues: {
      service_slug: service.slug,
      injection_method: initialMethod,
      field_name: defaultFieldName(initialMethod, service.auth_key_name),
      target_url: service.base_url ?? "",
      label: `${service.name} credential`,
      remote_crypto: true,
    },
  });
  const watchedFieldName = form.watch("field_name");

  async function handlePushCredential(data: PushNodeCredentialFormData) {
    if (!nodeId) return;
    try {
      const created = await pushCredentialMutation.mutateAsync(data);
      toast.success(translateUi("Credential push created"));
      window.location.assign(
        await buildStandaloneCredentialAcceptUrl(
          nodeId,
          created.id,
          `/services/${service.id}`,
        ),
      );
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError ? err.message : "Failed to push credential"),
      );
    }
  }

  return (
    <DetailSection title={translateUi("Push credential")}>
      <Form {...form}>
        <form
          className="space-y-4 p-5"
          onSubmit={(event) =>
            void form.handleSubmit(handlePushCredential)(event)
          }
        >
          <p className="text-14 text-muted-foreground">{translateUi("Create pending metadata for the node, then encrypt the secret in the browser on the accept page.")}</p>
          <div className="grid gap-4 md:grid-cols-2">
            <FormField
              control={form.control}
              name="injection_method"
              render={({ field }) => (
                <FormItem>
                  <FormLabel>{translateUi("Injection method")}</FormLabel>
                  <Select
                    value={field.value}
                    onValueChange={(value) => {
                      const method =
                        value as NodePendingCredentialInjectionMethod;
                      const previousDefault = defaultFieldName(
                        field.value,
                        service.auth_key_name,
                      );
                      const currentFieldName = form.getValues("field_name");
                      field.onChange(method);
                      if (
                        method === "ifttt-webhook" ||
                        currentFieldName.trim() === "" ||
                        currentFieldName === previousDefault
                      ) {
                        form.setValue(
                          "field_name",
                          defaultFieldName(method, service.auth_key_name),
                        );
                      }
                    }}
                  >
                    <FormControl>
                      <SelectTrigger>
                        <SelectValue />
                      </SelectTrigger>
                    </FormControl>
                    <SelectContent>
                      <SelectItem value="header">{translateUi("Header")}</SelectItem>
                      <SelectItem value="query-param">{translateUi("Query param")}</SelectItem>
                      <SelectItem value="path-prefix">{translateUi("Path prefix")}</SelectItem>
                      <SelectItem value="ifttt-webhook">{translateUi("IFTTT Webhooks")}</SelectItem>
                    </SelectContent>
                  </Select>
                  <FormMessage />
                </FormItem>
              )}
            />
            <FormField
              control={form.control}
              name="field_name"
              render={({ field }) => (
                <FormItem>
                  <FormLabel>{translateUi("Field name")}</FormLabel>
                  <FormControl>
                    <Input
                      readOnly={
                        form.watch("injection_method") === "ifttt-webhook"
                      }
                      {...field}
                    />
                  </FormControl>
                  <FormMessage />
                </FormItem>
              )}
            />
            <FormField
              control={form.control}
              name="target_url"
              render={({ field }) => (
                <FormItem>
                  <FormLabel>{translateUi("Target URL")}</FormLabel>
                  <FormControl>
                    <Input {...field} value={field.value ?? ""} />
                  </FormControl>
                  <FormMessage />
                </FormItem>
              )}
            />
            <FormField
              control={form.control}
              name="label"
              render={({ field }) => (
                <FormItem>
                  <FormLabel>{translateUi("Label")}</FormLabel>
                  <FormControl>
                    <Input {...field} value={field.value ?? ""} />
                  </FormControl>
                  <FormMessage />
                </FormItem>
              )}
            />
          </div>
          <div className="flex justify-end">
            <Button
              variant="primary"
              type="submit"
              disabled={!watchedFieldName.trim() || !service.slug || !nodeId}
              isLoading={pushCredentialMutation.isPending}
            >
              <ButtonIcon variant="primary">
                <Send className="h-3 w-3" />
              </ButtonIcon>{translateUi("Push")}</Button>
          </div>
        </form>
      </Form>
    </DetailSection>
  );
}

function AnonymousEndpointsSection({
  serviceId,
}: {
  readonly serviceId: string;
}) {
  useUiTranslation();
  const { data: endpoints, isLoading } = useAnonymousEndpoints(serviceId);
  const createMutation = useCreateAnonymousEndpoint(serviceId);
  const updateMutation = useUpdateAnonymousEndpoint(serviceId);
  const deleteMutation = useDeleteAnonymousEndpoint(serviceId);
  const form = useAppForm<
    AnonymousEndpointRuleFormInput,
    unknown,
    AnonymousEndpointRuleFormData
  >({
    resolver: zodResolver(anonymousEndpointCreateSchema),
    defaultValues: {
      enabled: false,
      method: "GET",
      path_pattern: "/public/**",
      daily_quota: 1000,
    },
  });

  const watchedPathPattern = form.watch("path_pattern");
  const createFormIsWideOpen =
    typeof watchedPathPattern === "string" &&
    isWideOpenAnonymousPattern(watchedPathPattern);

  async function handleCreate(data: AnonymousEndpointRuleFormData) {
    try {
      await createMutation.mutateAsync(data);
      form.reset({
        enabled: false,
        method: "GET",
        path_pattern: "/public/**",
        daily_quota: 1000,
      });
      toast.success(translateUi("Anonymous endpoint created"));
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError
          ? err.message
          : "Failed to create anonymous endpoint"),
      );
    }
  }

  async function handleRuleUpdate(variables: {
    serviceId: string;
    ruleId: string;
    data: Partial<AnonymousEndpointRuleFormData>;
  }) {
    try {
      const saved = await updateMutation.mutateAsync(variables);
      toast.success(translateUi("Anonymous endpoint updated"));
      return saved;
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError
          ? err.message
          : "Failed to update anonymous endpoint"),
      );
      throw err;
    }
  }

  async function handleDelete(ruleId: string) {
    try {
      await deleteMutation.mutateAsync(ruleId);
      toast.success(translateUi("Anonymous endpoint deleted"));
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError
          ? err.message
          : "Failed to delete anonymous endpoint"),
      );
      throw err;
    }
  }

  return (
    <DetailSection title={translateUi("Anonymous endpoints")}>
      <div className="space-y-5 p-5">
        <div className="flex items-center gap-2">
          <Globe2 className="h-4 w-4 text-primary-text" />
          <span className="type-card-title">{translateUi("Public proxy rules")}</span>
        </div>

        <Form {...form}>
          <form
            className="grid gap-3 md:grid-cols-[120px_minmax(180px,1fr)_140px_auto]"
            onSubmit={(event) => void form.handleSubmit(handleCreate)(event)}
          >
            <FormField
              control={form.control}
              name="method"
              render={({ field }) => (
                <FormItem>
                  <FormLabel>{translateUi("Method")}</FormLabel>
                  <Select
                    value={field.value}
                    onValueChange={(value) => field.onChange(value)}
                  >
                    <FormControl>
                      <SelectTrigger>
                        <SelectValue />
                      </SelectTrigger>
                    </FormControl>
                    <SelectContent>
                      {PUBLIC_METHODS.map((method) => (
                        <SelectItem key={method} value={method}>
                          {method}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                  <FormMessage />
                </FormItem>
              )}
            />
            <FormField
              control={form.control}
              name="path_pattern"
              render={({ field }) => (
                <FormItem>
                  <FormLabel>{translateUi("Path")}</FormLabel>
                  <FormControl>
                    <Input {...field} />
                  </FormControl>
                  <FormMessage />
                </FormItem>
              )}
            />
            <FormField
              control={form.control}
              name="daily_quota"
              render={({ field }) => (
                <FormItem>
                  <FormLabel>{translateUi("Daily quota")}</FormLabel>
                  <FormControl>
                    <Input
                      {...field}
                      type="number"
                      min={1}
                      value={
                        typeof field.value === "number" ||
                        typeof field.value === "string"
                          ? field.value
                          : ""
                      }
                    />
                  </FormControl>
                  <FormMessage />
                </FormItem>
              )}
            />
            <div className="flex items-end">
              <Button
                type="submit"
                variant="primary"
                isLoading={createMutation.isPending}
              >
                <ButtonIcon variant="primary">
                  <Plus className="h-3 w-3" />
                </ButtonIcon>{translateUi("Add")}</Button>
            </div>
          </form>
        </Form>

        {createFormIsWideOpen && <WideOpenAnonymousWarning />}

        <div className="space-y-2">
          {isLoading && <Skeleton className="h-12 w-full" />}
          {!isLoading && (!endpoints || endpoints.length === 0) && (
            <div className="rounded-lg border border-dashed border-border px-4 py-3 text-14 text-muted-foreground">{translateUi("No anonymous endpoints configured.")}</div>
          )}
          {endpoints?.map((rule) => (
            <AnonymousEndpointRow
              key={`${serviceId}:${rule.id}`}
              serviceId={serviceId}
              rule={rule}
              onUpdate={handleRuleUpdate}
              onDelete={handleDelete}
              isUpdating={updateMutation.isPending}
              isDeleting={deleteMutation.isPending}
            />
          ))}
        </div>
      </div>
    </DetailSection>
  );
}

const PUBLIC_METHODS = [
  "GET",
  "POST",
  "PUT",
  "PATCH",
  "DELETE",
  "HEAD",
  "OPTIONS",
] as const;

/**
 * Non-blocking advisory shown when an anonymous rule's path pattern is the
 * root wildcard `/**`. Such a rule matches every path and exposes the entire
 * downstream unauthenticated. The rule remains valid and savable; this only
 * prompts the admin to confirm the exposure is intentional.
 */
function WideOpenAnonymousWarning() {
  useUiTranslation();
  return (
    <div className="flex items-start gap-3 rounded-xl border border-warning/15 bg-warning/[0.04] px-4 py-3 text-14 text-warning">
      <span className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded-[6px] border border-warning/20 bg-warning/10">
        <AlertTriangle className="h-3.5 w-3.5" />
      </span>
      <p>{translateUi("This pattern (")}<code className="font-mono">/**</code>{translateUi(") matches every path and exposes the entire downstream service unauthenticated. Scope it to a specific prefix (e.g. ")}<code className="font-mono">/public/**</code>{translateUi(") unless full public access is intended.")}</p>
    </div>
  );
}

function AnonymousEndpointRow({
  serviceId,
  rule,
  onUpdate,
  onDelete,
  isUpdating,
  isDeleting,
}: {
  readonly serviceId: string;
  readonly rule: AnonymousEndpointRule;
  readonly onUpdate: (variables: {
    serviceId: string;
    ruleId: string;
    data: Partial<AnonymousEndpointRuleFormData>;
  }) => Promise<AnonymousEndpointRule>;
  readonly onDelete: (ruleId: string) => Promise<void>;
  readonly isUpdating: boolean;
  readonly isDeleting: boolean;
}) {
  useUiTranslation();
  const projection = (value: AnonymousEndpointRule) => ({
    enabled: value.enabled,
    method: value.method,
    path_pattern: value.path_pattern,
    daily_quota: value.daily_quota,
  });
  const [baseline, setBaseline] = useState(projection(rule));
  const [enabled, setEnabled] = useState(rule.enabled);
  const [method, setMethod] = useState(rule.method);
  const [pathPattern, setPathPattern] = useState(rule.path_pattern);
  const [dailyQuota, setDailyQuota] = useState(String(rule.daily_quota));
  const next = {
    enabled,
    method,
    path_pattern: pathPattern,
    daily_quota: Number(dailyQuota),
  };
  const patch = changedFields(baseline, next);
  const dirty = Object.keys(patch).length > 0;
  const conflicting = (data: Partial<AnonymousEndpointRuleFormData>) =>
    hasFieldConflicts(baseline, projection(rule), {
      ...data,
      ...("enabled" in data || "method" in data || "path_pattern" in data
        ? { enabled: true, method: true, path_pattern: true }
        : {}),
    });
  const stale = conflicting(patch);
  function reset(value: AnonymousEndpointRule) {
    setBaseline(projection(value));
    setEnabled(value.enabled);
    setMethod(value.method);
    setPathPattern(value.path_pattern);
    setDailyQuota(String(value.daily_quota));
  }
  const review = useChangeReview<{
    serviceId: string;
    ruleId: string;
    data: Partial<AnonymousEndpointRuleFormData>;
  }>(
    async (variables) => {
      const saved = await onUpdate(variables);
      reset(saved);
    },
    (variables) => conflicting(variables.data),
    `${serviceId}:${rule.id}`,
  );
  const deletion = useChangeReview<{ serviceId: string; ruleId: string }>(
    async (variables) => onDelete(variables.ruleId),
    false,
    `${serviceId}:${rule.id}`,
  );
  const showWideOpenWarning =
    enabled && isWideOpenAnonymousPattern(pathPattern);

  return (
    <div className="space-y-2">
      {review.dialog}
      {deletion.dialog}
      {stale && (
        <StaleFormNotice
          onReload={() => {
            reset(rule);
            review.cancel();
          }}
        />
      )}
      <div className="grid gap-3 rounded-lg border border-hairline bg-overlay p-3 md:grid-cols-[88px_120px_minmax(180px,1fr)_120px_auto_auto] md:items-center">
        <div className="flex items-center gap-2">
          <Switch
            checked={enabled}
            onCheckedChange={setEnabled}
            disabled={isUpdating || review.saving}
          />
          <Badge variant={rule.enabled ? "success" : "secondary"}>
            {rule.enabled ? translateUi("Enabled") : translateUi("Draft")}
          </Badge>
        </div>
        <Select
          disabled={isUpdating || review.saving}
          value={method}
          onValueChange={(value) =>
            setMethod(value as AnonymousEndpointRule["method"])
          }
        >
          <SelectTrigger>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {PUBLIC_METHODS.map((item) => (
              <SelectItem key={item} value={item}>
                {item}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Input
          disabled={isUpdating || review.saving}
          value={pathPattern}
          onChange={(e) => setPathPattern(e.target.value)}
        />
        <Input
          disabled={isUpdating || review.saving}
          type="number"
          min={1}
          value={dailyQuota}
          onChange={(e) => setDailyQuota(e.target.value)}
        />
        <Button
          size="sm"
          variant="outline"
          disabled={!dirty || isUpdating || stale}
          isLoading={isUpdating}
          onClick={() => {
            // Row edits must pass the same rules as creation — the backend
            // rejects quota 0 / bad patterns with a bare 400 otherwise.
            const parsed = anonymousEndpointUpdateSchema.safeParse({
              enabled,
              method,
              path_pattern: pathPattern,
              daily_quota: dailyQuota,
            });
            if (!parsed.success) {
              toast.error(
                translateErrorMessage(parsed.error.issues[0]?.message ?? "Invalid endpoint rule"),
              );
              return;
            }
            const data = changedFields(baseline, parsed.data);
            review.review({ serviceId, ruleId: rule.id, data }, [
              {
                field: "Public proxy rule",
                before: `${baseline.method} ${baseline.path_pattern}`,
                after: `${method} ${pathPattern}${showWideOpenWarning ? " — exposes every downstream path without authentication" : ""}`,
              },
              ...describeChanges(baseline, data),
            ]);
          }}
        >{translateUi("Save")}</Button>
        <Button
          size="sm"
          variant="destructive"
          disabled={isDeleting || isUpdating || review.saving}
          isLoading={isDeleting}
          onClick={() =>
            deletion.review({ serviceId, ruleId: rule.id }, [
              {
                field: "Delete public proxy rule",
                before: `${rule.method} ${rule.path_pattern}`,
                after: "Deleted",
              },
            ])
          }
        >
          <ButtonIcon variant="destructive">
            <Trash2 className="h-3 w-3 text-destructive" />
          </ButtonIcon>{translateUi("Delete")}</Button>
      </div>
      {showWideOpenWarning && <WideOpenAnonymousWarning />}
    </div>
  );
}

/**
 * Issue #416: viewer-scoped routing for an admin-catalog row.
 *
 * Three states driven by `service.your_binding_count`:
 *
 *   - `0`: viewer has no personal `UserService` for this catalog row.
 *     Show a "Bind in AI Services" CTA that hands off to `/keys` with
 *     the catalog slug pre-selected (the existing AddKeyDialog
 *     auto-open flow handles credential / endpoint / node selection).
 *   - `1`: exactly one personal binding -> render the editable
 *     `RoutingSection` so the admin can change routing in place. Same
 *     widget as `/keys/$id`; mutates the underlying `UserService`.
 *   - `>= 2`: multiple personal bindings -> show a disambiguation hint
 *     with a link to `/keys`. Picking arbitrarily would silently
 *     mutate one of the user's other bindings.
 */
function YourRoutingSection({
  service,
  onBindClick,
}: {
  readonly service: { readonly slug: string } & Pick<
    import("@/types/api").DownstreamService,
    "node_id" | "your_user_service_id" | "your_binding_count"
  >;
  readonly onBindClick: () => void;
}) {
  useUiTranslation();
  const count = service.your_binding_count ?? 0;
  const userServiceId = service.your_user_service_id ?? null;

  if (count === 1 && userServiceId) {
    return (
      <RoutingSection
        nodeId={service.node_id ?? null}
        serviceId={userServiceId}
        title={translateUi("Your Routing")}
        description={translateUi("Your personal routing for this service. Other users have their own.")}
      />
    );
  }

  return (
    <Card>
      <CardHeader className="pb-3">
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-2">
            <Router className="h-4 w-4 text-primary-text" />
            <CardTitle className="text-15">{translateUi("Your Routing")}</CardTitle>
          </div>
          <Button
            variant="outline"
            className="text-text-tertiary hover:text-muted-foreground"
            onClick={onBindClick}
          >
            {count === 0 ? translateUi("Bind in AI Services") : translateUi("Manage in AI Services")}
            <ButtonIcon>
              <ExternalLink className="h-3 w-3" />
            </ButtonIcon>
          </Button>
        </div>
        <CardDescription>{translateUi("Your personal routing for this service. Other users have their own.")}</CardDescription>
      </CardHeader>
      <CardContent className="space-y-3">
        {count === 0 ? (
          <p className="text-13 text-muted-foreground">{translateUi("You haven't bound this service to your account yet, so there's no routing to configure here.")}</p>
        ) : (
          <p className="text-13 text-muted-foreground">{translateUi("You have ")}{String(count)}{translateUi(" personal bindings for this service. Manage each one's routing in AI Services.")}</p>
        )}
      </CardContent>
    </Card>
  );
}
