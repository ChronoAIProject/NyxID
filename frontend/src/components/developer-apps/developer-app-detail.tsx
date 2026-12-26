import { TokenIssuerSelect } from "@/components/shared/token-issuer-select";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { Label, FieldHelp } from "@/components/ui/label";
import { useState } from "react";
import { useNavigate } from "@tanstack/react-router";
import {
  useDeleteDeveloperApp,
  useDeveloperApp,
  useRotateDeveloperAppSecret,
  useUpdateDeveloperApp,
} from "@/hooks/use-developer-apps";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Skeleton } from "@/components/ui/skeleton";
import { Checkbox } from "@/components/ui/checkbox";
import { chosenIssuer } from "@/lib/token-issuer";
import { ClientIssuer, ClientSecretDialog } from "@/components/shared/client-secret-dialog";
import { PageHeader } from "@/components/shared/page-header";
import { parseRedirectUris } from "@/lib/oauth";
import { ApiError } from "@/lib/api-client";
import { toast } from "sonner";
import { useCatalog } from "@/hooks/use-keys";
import { useBreadcrumbLabel } from "@/components/layout/dashboard-layout";
import { ConnectionWebhookSection } from "./connection-webhook-section";

const OIDC_SCOPES = [
  { id: "openid", label: "openid", required: true },
  { id: "profile", label: "profile", required: false },
  { id: "email", label: "email", required: false },
  {
    id: "offline_access",
    label: "offline_access",
    required: false,
    hint: "Allows refresh tokens for durable browser sessions",
  },
  {
    id: "proxy",
    label: "proxy",
    required: false,
    hint: "Allows access to NyxID proxy, LLM gateway, and MCP tools",
  },
  {
    id: "roles",
    label: "roles",
    required: false,
    hint: "Includes user roles and permissions in tokens",
  },
  {
    id: "groups",
    label: "groups",
    required: false,
    hint: "Includes user group memberships in tokens",
  },
] as const;

interface DeveloperAppDetailProps {
  readonly clientId: string;
  readonly backTo: { readonly to: string; readonly label: string; readonly search?: { tab: string } };
}

export function DeveloperAppDetail({
  clientId,
  backTo,
}: DeveloperAppDetailProps) {
  useUiTranslation();
  const navigate = useNavigate();
  const { data: app, isLoading } = useDeveloperApp(clientId);
  useBreadcrumbLabel(app?.client_name);
  const updateMutation = useUpdateDeveloperApp();
  const deleteMutation = useDeleteDeveloperApp();
  const rotateMutation = useRotateDeveloperAppSecret();

  const { data: catalog } = useCatalog({ includeAll: true });

  const [issuer, setIssuer] = useState<string | null | undefined>();
  const [editOpen, setEditOpen] = useState(false);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [rotateOpen, setRotateOpen] = useState(false);
  const [name, setName] = useState("");
  const [redirectUrisText, setRedirectUrisText] = useState("");
  const [editScopes, setEditScopes] = useState<readonly string[]>([]);
  const [editDefaultSlugs, setEditDefaultSlugs] = useState<readonly string[]>(
    [],
  );

  const [secretOpen, setSecretOpen] = useState(false);
  const [rotatedSecret, setRotatedSecret] = useState("");

  function openEditDialog() {
    if (!app) return;
    setIssuer(undefined);
    setName(app.client_name);
    setRedirectUrisText(app.redirect_uris.join("\n"));
    setEditScopes(app.allowed_scopes.split(/\s+/).filter(Boolean));
    setEditDefaultSlugs(app.default_service_catalog_slugs ?? []);
    setEditOpen(true);
  }

  function catalogServiceName(slug: string): string {
    return (catalog ?? []).find((entry) => entry.slug === slug)?.name ?? slug;
  }

  async function handleSave() {
    if (!app) return;
    const parsedUris = parseRedirectUris(redirectUrisText);

    if (!name.trim()) {
      toast.error(translateErrorMessage("Name is required"));
      return;
    }

    if (parsedUris.error) {
      toast.error(translateErrorMessage(parsedUris.error));
      return;
    }

    try {
      await updateMutation.mutateAsync({
        clientId: app.id,
        data: {
          ...(issuer !== undefined && { token_issuer: issuer }),
          name: name.trim(),
          ...(issuer === undefined || JSON.stringify(parsedUris.uris) !== JSON.stringify(app.redirect_uris)
            ? { redirect_uris: parsedUris.uris } : {}),
          ...(issuer === undefined || editScopes.join(" ") !== app.allowed_scopes
            ? { allowed_scopes: editScopes } : {}),
          default_service_catalog_slugs: editDefaultSlugs,
        },
      });
      toast.success(translateUi("Application updated"));
      setEditOpen(false);
    } catch (error) {
      toast.error(translateErrorMessage(error instanceof ApiError ? error.message : "Update failed"));
    }
  }

  async function handleRotateSecret() {
    if (!app) return;
    try {
      const result = await rotateMutation.mutateAsync(app.id);
      setRotatedSecret(result.client_secret);
      setRotateOpen(false);
      setSecretOpen(true);
      toast.success(translateUi("Client secret rotated"));
    } catch (error) {
      toast.error(translateErrorMessage(error instanceof ApiError ? error.message : "Rotate failed"));
    }
  }

  async function handleDelete() {
    if (!app) return;
    try {
      await deleteMutation.mutateAsync(app.id);
      toast.success(translateUi("Application deactivated"));
      setDeleteOpen(false);
      void navigate({ to: backTo.to, search: () => backTo.search ?? {} });
    } catch (error) {
      toast.error(translateErrorMessage(error instanceof ApiError ? error.message : "Delete failed"));
    }
  }

  if (isLoading) {
    return (
      <div className="space-y-6">
        <Skeleton className="h-10 w-56" />
        <Skeleton className="h-48 w-full" />
        <Skeleton className="h-40 w-full" />
      </div>
    );
  }

  if (!app) {
    return (
      <div className="space-y-4">
        <h2 className="type-metric md:type-metric tracking-tight">{translateUi("Developer App")}</h2>
        <p className="text-muted-foreground">{translateUi("App not found or you do not have access.")}</p>
        <Button
          variant="outline"
          onClick={() => void navigate({ to: backTo.to, search: () => backTo.search ?? {} })}
        >{translateUi("Back to ")}{backTo.label}
        </Button>
      </div>
    );
  }

  return (
    <div className="space-y-8">
      <PageHeader
        title={app.client_name}
        description={translateUi("Client details, redirect URIs, and OAuth metadata.")}
        actions={
          <>
            <Button variant="outline" onClick={openEditDialog}>{translateUi("Edit")}</Button>
            {app.client_type === "confidential" && (
              <Button
                variant="outline"
                onClick={() => setRotateOpen(true)}
              >{translateUi("Rotate Secret")}</Button>
            )}
            <Button variant="destructive" onClick={() => setDeleteOpen(true)}>{translateUi("Deactivate")}</Button>
          </>
        }
      />

      <Card>
        <CardHeader>
          <CardTitle>{translateUi("Credentials")}</CardTitle>
          <CardDescription>{translateUi("These values identify your OAuth client.")}</CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="flex flex-wrap gap-2">
            <Badge variant="secondary">{app.client_type}</Badge>
            <Badge variant={app.is_active ? "success" : "secondary"}>
              {app.is_active ? translateUi("Active") : translateUi("Inactive")}
            </Badge>
          </div>
          <div className="space-y-1">
            <p className="text-13 uppercase tracking-wide text-text-tertiary">{translateUi("Client ID")}</p>
            <p className="break-all font-mono text-14 text-foreground">
              {app.id}
            </p>
          </div>
          <ClientIssuer issuer={chosenIssuer(app)} />
          <div className="space-y-1">
            <p className="text-13 uppercase tracking-wide text-text-tertiary">{translateUi("Created At")}</p>
            <p className="text-14 text-foreground">
              {new Date(app.created_at).toLocaleString(getFormattingLocale())}
            </p>
          </div>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>{translateUi("Redirect URIs")}</CardTitle>
          <CardDescription>{translateUi("OAuth callback destinations configured for this client.")}</CardDescription>
        </CardHeader>
        <CardContent className="space-y-3">
          {app.redirect_uris.map((uri) => (
            <div
              key={uri}
              className="break-all rounded-lg border border-border bg-muted px-3 py-2 font-mono text-13"
            >
              {uri}
            </div>
          ))}
          {app.redirect_uris.length === 0 && (
            <p className="text-14 text-muted-foreground">{translateUi("No redirect URIs configured.")}</p>
          )}
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>{translateUi("Allowed Scopes")}</CardTitle>
          <CardDescription>{translateUi("OIDC scopes this client can request. Determines what user data and NyxID capabilities are included in tokens.")}</CardDescription>
        </CardHeader>
        <CardContent>
          <div className="flex flex-wrap gap-2">
            {app.allowed_scopes
              .split(/\s+/)
              .filter(Boolean)
              .map((scope) => (
                <Badge key={scope} variant="secondary">
                  {scope}
                </Badge>
              ))}
          </div>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>{translateUi("Default Services")}</CardTitle>
          <CardDescription>{translateUi("Services this app requests by default. The consent screen pre-selects the user's matching services; users can always adjust before approving.")}</CardDescription>
        </CardHeader>
        <CardContent>
          {(app.default_service_catalog_slugs ?? []).length > 0 ? (
            <div className="flex flex-wrap gap-2">
              {(app.default_service_catalog_slugs ?? []).map((slug) => (
                <Badge key={slug} variant="secondary">
                  {catalogServiceName(slug)}
                </Badge>
              ))}
            </div>
          ) : (
            <p className="text-14 text-muted-foreground">{translateUi("No default services declared. Users see a sign-in-only consent unless they customize.")}</p>
          )}
        </CardContent>
      </Card>

      <ConnectionWebhookSection
        clientId={app.id}
        webhookUrl={app.connection_webhook_url}
        enabled={app.connection_webhook_enabled}
      />

      <Dialog open={editOpen} onOpenChange={setEditOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{translateUi("Edit Developer App")}</DialogTitle>
            <DialogDescription>{translateUi("Update application name and redirect URIs.")}</DialogDescription>
          </DialogHeader>
          <div className="space-y-4">
            <div className="space-y-2">
              <Label htmlFor="edit-app-name">{translateUi("Application Name")}</Label>
              <Input
                id="edit-app-name"
                value={name}
                onChange={(event) => setName(event.target.value)}
              />
            </div>
            <div className="space-y-2">
              <Label

                htmlFor="edit-redirect-uris"
              >{translateUi("Redirect URIs (one per line)")}</Label>
              <textarea
                id="edit-redirect-uris"
                value={redirectUrisText}
                onChange={(event) => setRedirectUrisText(event.target.value)}
                className="flex min-h-[120px] w-full rounded-lg border border-input bg-transparent px-3 py-2 text-14 placeholder:text-muted-foreground focus-visible:outline-none focus-visible:border-input-focus"
              />
            </div>
            <TokenIssuerSelect
              followsAddress
              issuers={app.available_issuers}
              recommended={app.recommended_issuer}
              value={issuer === undefined ? app.token_issuer : issuer}
              onChange={setIssuer}
            />
            <div className="space-y-3">
              <Label>{translateUi("Allowed Scopes")}</Label>
              <div className="space-y-2">
                {OIDC_SCOPES.map((scope) => (
                  <div key={scope.id} className="flex items-start gap-2">
                    <Checkbox
                      id={`scope-edit-${scope.id}`}
                      checked={editScopes.includes(scope.id)}
                      disabled={scope.required}
                      onCheckedChange={(checked) => {
                        setEditScopes(
                          checked
                            ? [...editScopes, scope.id]
                            : editScopes.filter((s) => s !== scope.id),
                        );
                      }}
                    />
                    <div className="grid gap-0.5">
                      <Label
                        htmlFor={`scope-edit-${scope.id}`}
                        className="peer-disabled:cursor-not-allowed peer-disabled:opacity-70"
                      >
                        {scope.label}
                        {scope.required && (
                          <FieldHelp className="ml-1 text-muted-foreground">{translateUi("(required)")}</FieldHelp>
                        )}
                      </Label>
                      {"hint" in scope && scope.hint && (
                        <p className="text-13 text-muted-foreground">
                          {scope.hint}
                        </p>
                      )}
                    </div>
                  </div>
                ))}
              </div>
            </div>
            <div className="space-y-3">
              <div>
                <Label>{translateUi("Default Services")}</Label>
                <p className="text-13 text-muted-foreground">{translateUi("Catalog services this app requests at consent time. Users keep the final say.")}</p>
              </div>
              <div className="max-h-48 space-y-2 overflow-y-auto pr-1">
                {(catalog ?? []).map((entry) => (
                  <div key={entry.slug} className="flex items-start gap-2">
                    <Checkbox
                      id={`default-service-${entry.slug}`}
                      checked={editDefaultSlugs.includes(entry.slug)}
                      onCheckedChange={(checked) => {
                        setEditDefaultSlugs(
                          checked
                            ? [...editDefaultSlugs, entry.slug]
                            : editDefaultSlugs.filter(
                                (slug) => slug !== entry.slug,
                              ),
                        );
                      }}
                    />
                    <Label
                      htmlFor={`default-service-${entry.slug}`}
                      className="cursor-pointer"
                    >
                      {entry.name}
                      <span className="ml-1 text-muted-foreground">
                        {entry.slug}
                      </span>
                    </Label>
                  </div>
                ))}
                {(catalog ?? []).length === 0 && (
                  <p className="text-13 text-muted-foreground">{translateUi("No catalog services available.")}</p>
                )}
              </div>
            </div>
          </div>
          <DialogFooter>
            <Button variant="outline" onClick={() => setEditOpen(false)}>{translateUi("Cancel")}</Button>
            <Button
              variant="primary"
              onClick={() => void handleSave()}
              isLoading={updateMutation.isPending}
            >{translateUi("Save")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <ClientSecretDialog
        open={secretOpen}
        onOpenChange={setSecretOpen}
        clientSecret={rotatedSecret}
      />

      <Dialog open={deleteOpen} onOpenChange={setDeleteOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{translateUi("Deactivate Application")}</DialogTitle>
            <DialogDescription>{translateUi("This will disable OAuth authorization for this app. Existing tokens may stop working depending on downstream policy.")}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setDeleteOpen(false)}>{translateUi("Cancel")}</Button>
            <Button
              variant="destructive"
              onClick={() => void handleDelete()}
              isLoading={deleteMutation.isPending}
            >{translateUi("Deactivate")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={rotateOpen} onOpenChange={setRotateOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{translateUi("Rotate client secret?")}</DialogTitle>
            <DialogDescription>{translateUi("Your old client secret will stop working immediately. Every deployment using it will fail to authenticate until you update them with the new secret.")}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setRotateOpen(false)}>{translateUi("Cancel")}</Button>
            <Button
              variant="primary"
              onClick={() => void handleRotateSecret()}
              isLoading={rotateMutation.isPending}
            >{translateUi("Rotate Secret")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
