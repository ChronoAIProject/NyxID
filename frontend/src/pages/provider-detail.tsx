import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { ProviderServices } from "@/components/providers/provider-services";
import { useState } from "react";
import { useNavigate, useParams } from "@tanstack/react-router";
import { useProvider, useDeleteProvider } from "@/hooks/use-providers";
import { formatDate } from "@/lib/utils";
import { PageHeader } from "@/components/shared/page-header";
import { ServiceIcon } from "@/components/service-icon";
import { useBreadcrumbLabel } from "@/components/layout/dashboard-layout";
import { DetailSection } from "@/components/shared/detail-section";
import { DetailRow } from "@/components/shared/detail-row";
import { Skeleton } from "@/components/ui/skeleton";
import { Button, ButtonIcon } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { ErrorBanner } from "@/components/shared/error-banner";
import { ApiError } from "@/lib/api-client";
import { Pencil, Trash2 } from "lucide-react";
import { toast } from "sonner";

const PROVIDER_TYPE_LABELS: Readonly<Record<string, string>> = {
  get oauth2() { return translateUi("OAuth 2.0"); },
  get api_key() { return translateUi("API Key"); },
  get device_code() { return translateUi("Device Code"); },
  get telegram_widget() { return translateUi("Telegram Widget"); },
};

export function ProviderDetailPage() {
  useUiTranslation();
  const { providerId } = useParams({ strict: false }) as {
    providerId: string;
  };
  const navigate = useNavigate();
  const { data: provider, isLoading, error, refetch } = useProvider(providerId);
  const deleteMutation = useDeleteProvider();
  const [deleteOpen, setDeleteOpen] = useState(false);

  useBreadcrumbLabel(provider?.name);

  async function handleDelete() {
    if (!provider) return;
    try {
      await deleteMutation.mutateAsync(provider.id);
      toast.success(translateUi("Provider deleted successfully"));
      void navigate({ to: "/providers/manage" });
    } catch {
      toast.error(translateErrorMessage("Failed to delete provider"));
    } finally {
      setDeleteOpen(false);
    }
  }

  if (isLoading) {
    return (
      <div className="space-y-6">
        <Skeleton className="h-10 w-64" />
        <Skeleton className="h-64 w-full" />
        <Skeleton className="h-48 w-full" />
      </div>
    );
  }

  if (error || !provider) {
    return (
      <div className="space-y-8">
        <PageHeader title={translateUi("Provider Not Found")} />
        <ErrorBanner
          message={error instanceof ApiError ? error.message : translateUi("The provider you are looking for does not exist or has been deleted.")}
          onRetry={refetch}
        />
      </div>
    );
  }

  const isOAuth = provider.provider_type === "oauth2";
  const isDeviceCode = provider.provider_type === "device_code";
  const isApiKey = provider.provider_type === "api_key";
  const isTelegram = provider.provider_type === "telegram_widget";

  return (
    <div className="space-y-8">
      <PageHeader
        title={provider.name}
        description={provider.description ?? undefined}
        leading={
          <ServiceIcon
            slug={provider.slug}
            iconUrl={provider.icon_url}
            size="md"
          />
        }
        actions={
          <>
            <Button
              variant="outline"
              className="text-text-tertiary hover:text-muted-foreground"
              onClick={() =>
                void navigate({
                  to: "/providers/$providerId/edit",
                  params: { providerId },
                })
              }
            >
              <ButtonIcon><Pencil className="h-3 w-3" /></ButtonIcon>{translateUi("Edit")}</Button>
            <Button
              variant="destructive"
              onClick={() => setDeleteOpen(true)}
            >
              <ButtonIcon variant="destructive"><Trash2 className="h-3 w-3 text-destructive" /></ButtonIcon>{translateUi("Delete")}</Button>
          </>
        }
      />

      <ProviderServices provider={provider} />

      <DetailSection title={translateUi("General")}>
        <DetailRow label={translateUi("Slug")} value={provider.slug} copyable />
        <DetailRow
          label={translateUi("Provider Type")}
          value={
            PROVIDER_TYPE_LABELS[provider.provider_type] ??
            provider.provider_type
          }
          badge
        />
        {(provider.provider_type === "oauth2" ||
          provider.provider_type === "device_code") && (
          <DetailRow
            label={translateUi("Credential Mode")}
            value={
              provider.credential_mode === "admin"
                ? "Admin Only"
                : provider.credential_mode === "user"
                  ? "User Provided"
                  : provider.credential_mode === "both"
                    ? "Admin or User"
                    : provider.credential_mode
            }
            badge
          />
        )}
        <DetailRow
          label={translateUi("Status")}
          value={provider.is_active ? "Active" : "Inactive"}
          badge
          badgeVariant={provider.is_active ? "success" : "secondary"}
        />
        <DetailRow label={translateUi("Created")} value={formatDate(provider.created_at)} />
        <DetailRow label={translateUi("Updated")} value={formatDate(provider.updated_at)} />
      </DetailSection>

      {isOAuth && (
        <>

          <DetailSection title={translateUi("OAuth 2.0 Configuration")}>
            <DetailRow
              label={translateUi("OAuth Configured")}
              value={provider.has_oauth_config ? "Yes" : "No"}
              badge
              badgeVariant={provider.has_oauth_config ? "success" : "secondary"}
            />
            <DetailRow
              label={translateUi("Supports PKCE")}
              value={provider.supports_pkce ? "Yes" : "No"}
              badge
              badgeVariant={provider.supports_pkce ? "success" : "secondary"}
            />
            {provider.provider_type === "oauth2" && (
              <DetailRow
                label={translateUi("Authorization nonce required")}
                value={provider.authorization_nonce_required ? translateUi("Yes (hosted OAuth)") : translateUi("No")}
              />
            )}
            {provider.oauth_resource && (
              <DetailRow label={translateUi("OAuth resource URL")} value={provider.oauth_resource} />
            )}
            {provider.default_scopes && provider.default_scopes.length > 0 && (
              <div className="flex items-start justify-between px-4 py-2.5 text-14">
                <span className="text-muted-foreground">{translateUi("Default Scopes")}</span>
                <div className="flex flex-wrap gap-1 justify-end max-w-[60%]">
                  {provider.default_scopes.map((scope) => (
                    <Badge key={scope} variant="secondary">
                      {scope}
                    </Badge>
                  ))}
                </div>
              </div>
            )}
          </DetailSection>
        </>
      )}

      {isDeviceCode && (
        <>

          <DetailSection title={translateUi("Device Code Configuration (RFC 8628)")}>
            <DetailRow
              label={translateUi("OAuth Configured")}
              value={provider.has_oauth_config ? "Yes" : "No"}
              badge
              badgeVariant={provider.has_oauth_config ? "success" : "secondary"}
            />
            {provider.device_code_url && (
              <DetailRow
                label={translateUi("Device Code URL")}
                value={provider.device_code_url}
                copyable
              />
            )}
            {provider.device_token_url && (
              <DetailRow
                label={translateUi("Device Token URL")}
                value={provider.device_token_url}
                copyable
              />
            )}
            {provider.hosted_callback_url && (
              <DetailRow
                label={translateUi("Hosted Callback URL (legacy)")}
                value={provider.hosted_callback_url}
                copyable
              />
            )}
            {provider.default_scopes && provider.default_scopes.length > 0 && (
              <div className="flex items-start justify-between px-4 py-2.5 text-14">
                <span className="text-muted-foreground">{translateUi("Default Scopes")}</span>
                <div className="flex flex-wrap gap-1 justify-end max-w-[60%]">
                  {provider.default_scopes.map((scope) => (
                    <Badge key={scope} variant="secondary">
                      {scope}
                    </Badge>
                  ))}
                </div>
              </div>
            )}
          </DetailSection>
        </>
      )}

      {isApiKey && (
        <>

          <DetailSection title={translateUi("API Key Configuration")}>
            {provider.api_key_instructions && (
              <div className="px-4 py-2.5 text-14">
                <span className="text-muted-foreground block mb-1">{translateUi("Instructions")}</span>
                <p className="whitespace-pre-wrap text-14">
                  {provider.api_key_instructions}
                </p>
              </div>
            )}
            {provider.api_key_url && (
              <DetailRow
                label={translateUi("API Key URL")}
                value={provider.api_key_url}
                copyable
              />
            )}
          </DetailSection>
        </>
      )}

      {isTelegram && (
        <>

          <DetailSection title={translateUi("Telegram Widget Configuration")}>
            <DetailRow
              label={translateUi("Configured")}
              value={provider.has_oauth_config ? "Yes" : "No"}
              badge
              badgeVariant={provider.has_oauth_config ? "success" : "secondary"}
            />
            <DetailRow
              label={translateUi("Bot Username")}
              value={
                provider.client_id_param_name
                  ? `@${provider.client_id_param_name}`
                  : "Not set"
              }
              copyable={provider.client_id_param_name !== null}
            />
          </DetailSection>
        </>
      )}

      {(provider.icon_url || provider.documentation_url) && (
        <>

          <DetailSection title={translateUi("Display")}>
            {provider.icon_url && (
              <DetailRow label={translateUi("Icon URL")} value={provider.icon_url} copyable />
            )}
            {provider.documentation_url && (
              <DetailRow
                label={translateUi("Documentation URL")}
                value={provider.documentation_url}
                copyable
              />
            )}
          </DetailSection>
        </>
      )}

      <Dialog open={deleteOpen} onOpenChange={setDeleteOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{translateUi("Delete Provider")}</DialogTitle>
            <DialogDescription>{translateUi("Are you sure you want to delete \"")}{provider.name}{translateUi("\"? This will deactivate the provider and revoke all user tokens. This action cannot be undone.")}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setDeleteOpen(false)}>{translateUi("Cancel")}</Button>
            <Button
              variant="destructive"
              onClick={() => void handleDelete()}
              isLoading={deleteMutation.isPending}
            >{translateUi("Delete")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
