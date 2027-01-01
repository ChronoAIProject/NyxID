import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useState, useEffect } from "react";
import { Link, useNavigate } from "@tanstack/react-router";
import {
  useAllAdminedApiKeys,
  useDeleteApiKey,
  useRotateApiKey,
} from "@/hooks/use-api-keys";
import { useApiKeyRenewal } from "@/hooks/use-api-key-renewal";
import { DeleteKeyDescription } from "@/components/dashboard/api-key-detail/delete-key-dialog";
import { OrgAvatar } from "@/components/orgs/org-avatar";
import type { ApiKey } from "@/types/api";
import { formatDate, formatRelativeTime, copyToClipboard } from "@/lib/utils";
import { Switch } from "@/components/ui/switch";
import { Label } from "@/components/ui/label";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Table,
  TableHeader,
  TableBody,
  TableRow,
  TableHead,
  TableCell,
} from "@/components/ui/table";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Skeleton } from "@/components/ui/skeleton";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { MoreVertical, RefreshCw, Trash2, Copy, Check } from "lucide-react";
import { Card, CardContent } from "@/components/ui/card";
import { CogsIcon } from "@/components/icons/empty-state";
import { toast } from "sonner";

function parseScopesString(scopes: string): readonly string[] {
  if (!scopes || scopes.trim().length === 0) return [];
  return scopes.trim().split(/\s+/);
}

function servicesSummary(key: ApiKey): string {
  if (key.allow_all_services) return translateUi("All services");
  const count = key.allowed_service_ids?.length ?? 0;
  if (key.allow_auto_connected_services)
    return count
      ? `${String(count)} selected + all platform services`
      : translateUi("All platform services");
  if (count === 0) return "—";
  return `${String(count)} service${count === 1 ? "" : "s"}`;
}

function scopeBadgeVariant(scope: string): "info" | "warning" {
  return scope === "write" || scope === "delete" ? "warning" : "info";
}

function AppKeyInfo({ apiKey }: { readonly apiKey: ApiKey }) {
  const { creator, expired, renewal } = useApiKeyRenewal(apiKey);
  return (
    <div className="mt-0.5 type-secondary whitespace-normal [overflow-wrap:anywhere]">
      <p className="text-text-tertiary">{creator}</p>
      {expired && <p className="text-destructive">{renewal ?? translateUi("Expired")}</p>}
    </div>
  );
}

function RotateItem({ apiKey, onRotate }: {
  readonly apiKey: ApiKey;
  readonly onRotate: (key: ApiKey) => Promise<void>;
}) {
  const { canRotate } = useApiKeyRenewal(apiKey);
  return (
    <DropdownMenuItem
      onClick={() => void onRotate(apiKey)}
      disabled={!canRotate}
    >
      <RefreshCw className="mr-2 h-4 w-4" aria-hidden="true" />{translateUi("Rotate")}</DropdownMenuItem>
  );
}

export function ApiKeyTable({
  viewMode = "table",
}: {
  readonly viewMode?: "grid" | "table";
} = {}) {
  useUiTranslation();
  const navigate = useNavigate();
  const { data: allApiKeys, isLoading } = useAllAdminedApiKeys();
  const [showAssistantKeys, setShowAssistantKeys] = useState(false);
  const apiKeys = (allApiKeys ?? []).filter((key) =>
    showAssistantKeys || key.platform !== "nyxid-assistant",
  );
  const deleteMutation = useDeleteApiKey();
  const rotateMutation = useRotateApiKey();
  const [deleteTarget, setDeleteTarget] = useState<ApiKey | null>(null);
  const [newKeyValue, setNewKeyValue] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 2000);
    return () => clearTimeout(timer);
  }, [copied]);

  async function handleDelete() {
    if (!deleteTarget) return;
    try {
      await deleteMutation.mutateAsync(deleteTarget.id);
      toast.success(translateUi("API key revoked successfully"));
      setDeleteTarget(null);
    } catch {
      toast.error(translateErrorMessage("Failed to revoke API key"));
    }
  }

  async function handleRotate(key: ApiKey) {
    try {
      const result = await rotateMutation.mutateAsync(key.id);
      setNewKeyValue(result.full_key);
      toast.success(translateUi("API key rotated successfully"));
    } catch {
      toast.error(translateErrorMessage("Failed to rotate API key"));
    }
  }

  async function handleCopyKey() {
    if (!newKeyValue) return;
    try {
      await copyToClipboard(newKeyValue);
      setCopied(true);
    } catch {
      toast.error(translateErrorMessage("Failed to copy to clipboard"));
    }
  }

  if (isLoading) {
    return (
      <div className="space-y-3">
        {Array.from({ length: 3 }).map((_, i) => (
          <Skeleton key={`skel-${String(i)}`} className="h-12 w-full" />
        ))}
      </div>
    );
  }

  if (!allApiKeys || allApiKeys.length === 0) {
    return (
      <div className="flex flex-col items-center justify-center gap-1 py-12 text-center">
        <CogsIcon className="h-64 w-64 text-muted-foreground/30" />
        <div className="space-y-1">
          <p className="type-row-title text-muted-foreground">{translateUi("No API keys yet")}</p>
          <p className="text-13 text-muted-foreground">{translateUi("Create one to get started.")}</p>
        </div>
      </div>
    );
  }

  function renderActions(key: ApiKey) {
    return (
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button variant="ghost" size="icon" className="h-7 w-7">
            <MoreVertical className="h-3.5 w-3.5" aria-hidden="true" />
            <span className="sr-only">{translateUi("Actions for ")}{key.name}</span>
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          <RotateItem apiKey={key} onRotate={handleRotate} />
          <DropdownMenuItem
            onClick={() => setDeleteTarget(key)}
            className="text-destructive focus:text-destructive"
            disabled={!key.is_active}
          >
            <Trash2 className="mr-2 h-4 w-4 text-destructive" aria-hidden="true" />{translateUi("Revoke")}</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    );
  }

  const gridView = (
    <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
      {apiKeys.map((key) => {
        const scopesList = parseScopesString(key.scopes);
        const source = key.credential_source;
        const isOrg = source?.type === "org";
        const ownerLabel = isOrg ? source.org_name : "Personal";
        return (
          <div key={key.id} className="relative h-full">
            <div
              className="absolute right-3 top-3 z-10"
              onClick={(e) => e.stopPropagation()}
              onKeyDown={(e) => e.stopPropagation()}
            >
              {renderActions(key)}
            </div>
            <Link to="/keys/api-key/$keyId" params={{ keyId: key.id }} className="h-full block">
              <Card className="h-full transition-colors duration-300 hover:border-hairline-strong hover:bg-accent/30">
                <CardContent className="flex h-full min-h-[140px] flex-col gap-3 p-4">
                  <div className="flex items-start justify-between gap-2 pr-8">
                    <div className="min-w-0">
                      <p className="truncate type-row-title text-foreground">{key.name}</p>
                      <code className="text-14 font-mono text-muted-foreground">{key.key_prefix}••••••••</code>
                      {key.created_by_app && <AppKeyInfo apiKey={key} />}
                    </div>
                  </div>
                  <div className="flex flex-wrap gap-1">
                    {key.platform && <Badge variant="secondary">{key.platform}</Badge>}
                    {key.platform === "nyxid-assistant" && (
                      <span className="text-12 text-text-tertiary">{translateUi("System-managed by the NyxID assistant")}</span>
                    )}
                    {scopesList.map((scope) => (
                      <Badge key={scope} variant={scopeBadgeVariant(scope)}>
                        {scope.charAt(0).toUpperCase() + scope.slice(1)}
                      </Badge>
                    ))}
                  </div>
                  <div className="mt-auto flex flex-wrap gap-x-4 gap-y-1 text-13 text-muted-foreground">
                    <span>{ownerLabel}</span>
                    <span>{servicesSummary(key)}</span>
                    <span>{key.bindings_count > 0 ? translateUi("{{count}} bindings", { count: key.bindings_count }) : translateUi("No bindings")}</span>
                    <span>{key.last_used_at ? translateUi("Used {{value1}}", { value1: formatRelativeTime(key.last_used_at) }) : translateUi("Never used")}</span>
                  </div>
                </CardContent>
              </Card>
            </Link>
          </div>
        );
      })}
    </div>
  );

  const tableView = (
    <>
      {/* Mobile card view */}
      <div className="flex flex-col gap-3 md:hidden">
        {apiKeys.map((key) => {
          const scopesList = parseScopesString(key.scopes);
          const source = key.credential_source;
          const isOrg = source?.type === "org";
          return (
            <div
              key={key.id}
              role="button"
              tabIndex={0}
              onClick={() => void navigate({ to: "/keys/api-key/$keyId", params: { keyId: key.id } })}
              onKeyDown={(e) => { if (e.key === "Enter") void navigate({ to: "/keys/api-key/$keyId", params: { keyId: key.id } }); }}
              className="relative rounded-xl border border-border/50 bg-card p-4 transition-colors hover:bg-overlay cursor-pointer"
            >
              <div className="absolute right-3 top-3" onClick={(e) => e.stopPropagation()} onKeyDown={(e) => e.stopPropagation()}>
                {renderActions(key)}
              </div>
              <p className="pr-10 type-card-title text-foreground truncate">{key.name}</p>
              <code className="text-14 font-mono text-muted-foreground">{key.key_prefix}••••••••</code>
              {key.created_by_app && <AppKeyInfo apiKey={key} />}
              <div className="mt-2 flex flex-wrap gap-1">
                {key.platform && <Badge variant="secondary">{key.platform}</Badge>}
                {key.platform === "nyxid-assistant" && (
                  <span className="text-12 text-text-tertiary">{translateUi("System-managed by the NyxID assistant")}</span>
                )}
                {scopesList.map((scope) => (
                  <Badge key={scope} variant={scopeBadgeVariant(scope)}>
                    {scope.charAt(0).toUpperCase() + scope.slice(1)}
                  </Badge>
                ))}
              </div>
              <div className="mt-3 flex flex-wrap gap-x-4 gap-y-1 text-13 text-muted-foreground">
                <span>{isOrg ? source.org_name : translateUi("Personal")}</span>
                <span>{servicesSummary(key)}</span>
                <span>{key.last_used_at ? translateUi("Used {{value1}}", { value1: formatRelativeTime(key.last_used_at) }) : translateUi("Never used")}</span>
              </div>
            </div>
          );
        })}
      </div>

      {/* Desktop table view */}
      <div className="hidden md:block rounded-xl border border-border/50 bg-card overflow-hidden">
        <Table>
          <TableHeader>
            <TableRow className="border-border/50 hover:bg-transparent">
              <TableHead className="w-[22%]">{translateUi("Name")}</TableHead>
              <TableHead className="w-[14%]">{translateUi("Key")}</TableHead>
              <TableHead className="w-[12%]">{translateUi("Platform")}</TableHead>
              <TableHead className="w-[14%]">{translateUi("Scopes")}</TableHead>
              <TableHead className="w-[10%]">{translateUi("Services")}</TableHead>
              <TableHead className="w-[10%]">{translateUi("Bindings")}</TableHead>
              <TableHead className="w-[14%]">{translateUi("Last Used")}</TableHead>
              <TableHead className="w-10">{translateUi("Actions")}</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {apiKeys.map((key) => {
              const scopesList = parseScopesString(key.scopes);
              const source = key.credential_source;
              const isOrg = source?.type === "org";
              const ownerLabel = isOrg ? source.org_name : "Personal";
              return (
                <TableRow
                  key={key.id}
                  className="border-border/30 cursor-pointer hover:bg-overlay"
                  onClick={() => void navigate({ to: "/keys/api-key/$keyId", params: { keyId: key.id } })}
                >
                  <TableCell>
                    <p className="truncate font-medium text-foreground">
                      {key.name}
                    </p>
                    <p className="truncate text-13 text-text-tertiary mt-0.5">
                      {isOrg ? (
                        <span className="inline-flex items-center gap-1">
                          <OrgAvatar
                            avatarUrl={source.avatar_url ?? null}
                            displayName={source.org_name}
                            className="h-3.5 w-3.5 text-12"
                          />
                          {ownerLabel}
                        </span>
                      ) : (
                        ownerLabel
                      )}
                    </p>
                    {key.created_by_app && <AppKeyInfo apiKey={key} />}
                  </TableCell>

                  <TableCell>
                    <code className="font-mono text-14 text-muted-foreground">
                      {key.key_prefix}••••••••
                    </code>
                  </TableCell>

                  <TableCell className="whitespace-nowrap">
                    {key.platform ? (
                      <>
                        <Badge variant="secondary">{key.platform}</Badge>
                        {key.platform === "nyxid-assistant" && (
                          <span className="ml-2 text-12 text-text-tertiary">{translateUi("System-managed by the NyxID assistant")}</span>
                        )}
                      </>
                    ) : (
                      <span className="text-text-tertiary">—</span>
                    )}
                  </TableCell>

                  <TableCell>
                    <div className="flex flex-wrap gap-1">
                      {scopesList.length > 0 ? (
                        scopesList.map((scope) => (
                          <Badge key={scope} variant={scopeBadgeVariant(scope)}>
                            {scope.charAt(0).toUpperCase() + scope.slice(1)}
                          </Badge>
                        ))
                      ) : (
                        <span className="text-text-tertiary">—</span>
                      )}
                    </div>
                  </TableCell>

                  <TableCell className="text-muted-foreground">
                    {servicesSummary(key)}
                  </TableCell>

                  <TableCell className="text-muted-foreground">
                    {key.bindings_count > 0
                      ? translateUi("{{value1}} binding{{value2}}", { value1: String(key.bindings_count), value2: key.bindings_count === 1 ? "" : "s" })
                      : <span className="text-text-tertiary">—</span>}
                  </TableCell>

                  <TableCell>
                    <p className="text-muted-foreground">
                      {key.last_used_at
                        ? formatRelativeTime(key.last_used_at)
                        : <span className="text-text-tertiary">—</span>}
                    </p>
                    <p className="text-12 text-text-tertiary mt-0.5">{translateUi("Created ")}{formatDate(key.created_at)}
                    </p>
                  </TableCell>

                  <TableCell onClick={(e) => e.stopPropagation()}>
                    {renderActions(key)}
                  </TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      </div>
    </>
  );

  return (
    <>
      <div className="mb-4 flex items-center gap-2">
        <Switch
          id="show-assistant-chat-keys"
          checked={showAssistantKeys}
          onCheckedChange={setShowAssistantKeys}
        />
        <Label htmlFor="show-assistant-chat-keys">{translateUi("Show assistant chat keys")}</Label>
      </div>
      {apiKeys.length ? (viewMode === "grid" ? gridView : tableView) : (
        <p className="py-8 text-center text-14 text-muted-foreground">{translateUi("Assistant chat keys are hidden. Turn on the toggle to view them.")}</p>
      )}

      <Dialog
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{translateUi("Revoke API Key")}</DialogTitle>
            {deleteTarget && <DeleteKeyDescription apiKey={deleteTarget} />}
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setDeleteTarget(null)}>{translateUi("Cancel")}</Button>
            <Button
              variant="destructive"
              onClick={() => void handleDelete()}
              isLoading={deleteMutation.isPending}
            >{translateUi("Revoke Key")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog
        open={newKeyValue !== null}
        onOpenChange={(open) => {
          if (!open) {
            setNewKeyValue(null);
            setCopied(false);
          }
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{translateUi("New API Key")}</DialogTitle>
            <DialogDescription>{translateUi("Copy your new API key now. You will not be able to see it again.")}</DialogDescription>
          </DialogHeader>
          <div className="flex items-center gap-2">
            <code className="flex-1 rounded-lg bg-muted p-3 font-mono text-14 break-all select-all">
              {newKeyValue}
            </code>
            <Button
              variant="outline"
              size="icon"
              onClick={() => void handleCopyKey()}
              aria-label={translateUi("Copy API key to clipboard")}
            >
              {copied ? (
                <Check className="h-4 w-4 text-success" aria-hidden="true" />
              ) : (
                <Copy className="h-4 w-4" aria-hidden="true" />
              )}
            </Button>
          </div>
          <DialogFooter>
            <Button
              variant="primary"
              onClick={() => {
                setNewKeyValue(null);
                setCopied(false);
              }}
            >{translateUi("Done")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  );
}
