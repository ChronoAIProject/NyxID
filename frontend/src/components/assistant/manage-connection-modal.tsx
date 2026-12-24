import { CredentialCheck } from "./credential-check";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { Label } from "@/components/ui/label";
import { useContext, useId, useState } from "react";
import { QueryClientContext } from "@tanstack/react-query";
import { createPortal } from "react-dom";
import { Link } from "@tanstack/react-router";
import { Copy, ExternalLink, Loader2 } from "lucide-react";
import { toast } from "sonner";
import { ServiceIcon } from "@/components/service-icon";
import { BrandIcon } from "./brand-icon";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  GroupedList,
  GroupedRow,
  GroupedInput,
  GroupedSaveBar,
} from "@/components/ui/grouped-list";
import { Switch } from "@/components/ui/switch";
import { AssistantButton } from "./ui/button";
import { TunedSwitch } from "./ui/tuned-switch";
import { PLUGIN_ICON_TILE, PluginSidePanel } from "./plugin-side-panel";
import { ASSISTANT_FIELD } from "./grant-pills";
// The problem-status colour (`workspace-status-destructive`) lives here.
import "./workspace-pages.css";
import {
  useDeleteKey,
  useCatalogEntry,
  useKey,
  useUpdateExternalApiKey,
  useUpdateKey,
} from "@/hooks/use-keys";
import { api, ApiError } from "@/lib/api-client";
import { cn, formatDate } from "@/lib/utils";
import { connectorInitial } from "@/lib/assistant/plugins";
import { credentialVerificationMeta } from "@/lib/credential-verification";
import {
  credentialStatusMeta,
  isProblemStatus,
  isReconnectableStatus,
  reconnectLabel,
} from "@/lib/credential-status";
import type { CatalogEntry, KeyInfo } from "@/types/keys";
import { AddKeyDialog } from "@/components/dashboard/add-key-dialog";
import { GrantCascadeDialog } from "@/components/shared/grant-cascade-dialog";
import { DeleteConnectionDialog } from "@/components/shared/delete-connection-dialog";
import {
  parseGrantCascadeDetails,
  type GrantCascadeDetails,
} from "@/schemas/oauth-revocation";

/**
 * Whether the current user may mutate this connection — the same rule the
 * full key-detail page uses (key-detail.tsx:2043): org-sourced credentials
 * are read-only to non-admin members, and auto-connected (platform-managed)
 * services can never be modified. Matches the backend's own authorization so
 * the modal never offers a control that would only error.
 */
function canModifyKey(key: KeyInfo): boolean {
  const source = key.credential_source;
  const readOnly = source?.type === "org" && source.role !== "admin";
  return (
    !readOnly && !key.auto_connected && key.credential_binding !== "platform"
  );
}

function readOnlyReason(key: KeyInfo): string {
  if (key.auto_connected || key.credential_binding === "platform") {
    return "Platform-managed connection — manage it from the service catalog.";
  }
  return "Managed by your organization — an org admin can change it.";
}

/**
 * Whether a pasted secret can replace this credential. OAuth and node-managed
 * credentials aren't user-held strings, and a connection still awaiting its
 * first auth has nothing to rotate — the same gate `ApiKeySection` applies on
 * the Studio page (key-detail.tsx:453).
 */
function canReplaceCredential(key: KeyInfo): boolean {
  return (
    Boolean(key.api_key_id) &&
    key.credential_type !== "oauth2" &&
    key.credential_type !== "node_managed" &&
    key.status !== "pending_auth"
  );
}

/**
 * Whether a fresh authorization can repair this connection — the same gate
 * the Studio page applies before offering its Reconnect button
 * (key-detail.tsx `canReconnect`). Only OAuth-shaped credentials can be
 * repaired this way; a pasted API key is fixed by replacing the secret.
 */
function canReconnect(
  key: KeyInfo,
  catalogEntry: CatalogEntry | undefined,
): boolean {
  const providerCanAuthorize =
    key.credential_type === "oauth2" ||
    catalogEntry?.provider_type === "oauth2" ||
    catalogEntry?.provider_type === "device_code";
  return (
    canModifyKey(key) &&
    providerCanAuthorize &&
    (key.credential_missing || isReconnectableStatus(key.status))
  );
}

function DetailRow({
  label,
  children,
}: {
  readonly label: string;
  readonly children: React.ReactNode;
}) {
  useUiTranslation();
  return <GroupedRow title={label} accessory={children} />;
}

type PanelTone = "done" | "ask" | "stop" | "faint";

const PANEL_TONE: Readonly<Record<PanelTone, { text: string; dot: string }>> = {
  done: { text: "text-done", dot: "bg-done" },
  ask: { text: "text-ask", dot: "bg-ask-dot" },
  stop: { text: "text-stop", dot: "bg-stop" },
  faint: { text: "text-faint", dot: "bg-faint" },
};

function panelTone(variant: string | undefined): PanelTone {
  if (variant === "success") return "done";
  if (variant === "warning") return "ask";
  if (variant === "destructive") return "stop";
  return "faint";
}

/** The side panel's status: a coloured dot and label (mockup `.pst`). */
function PanelStatus({ label, tone }: { readonly label: string; readonly tone: PanelTone }) {
  return (
    <p className={cn("inline-flex items-center gap-1.5 type-secondary-emphasis", PANEL_TONE[tone].text)}>
      <span aria-hidden className={cn("size-[7px] shrink-0 rounded-full", PANEL_TONE[tone].dot)} />
      {label}
    </p>
  );
}

/** A small grey label above its value (mockup `.kv`). */
function PanelField({ label, children }: { readonly label: string; readonly children: React.ReactNode }) {
  return (
    <div>
      <dt className="type-secondary-emphasis text-faint">{label}</dt>
      <dd className="break-words type-body text-muted-foreground">{children}</dd>
    </div>
  );
}

/**
 * The real credential check behind the panel's "Check now": the same
 * `POST /keys/{id}/verify` the shared CredentialCheck runs, then a refresh of
 * the key queries so the new verdict shows.
 */
function useCredentialCheckNow(keyId: string) {
  // Read from context like CredentialCheck: hosts that mock the key hooks
  // render this panel without a QueryClientProvider.
  const queryClient = useContext(QueryClientContext);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  async function check() {
    setBusy(true);
    setFailed(false);
    try {
      await api.post(`/keys/${encodeURIComponent(keyId)}/verify`, {});
      await queryClient?.invalidateQueries({ queryKey: ["keys"] });
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  }
  return { busy, failed, check };
}

/** The side panel's Replace: a label-above-value row that opens a field in place. */
function PanelReplaceCredential({ apiKeyId }: { readonly apiKeyId: string }) {
  useUiTranslation();
  const [open, setOpen] = useState(false);
  const [credential, setCredential] = useState("");
  const updateApiKey = useUpdateExternalApiKey();
  const hintId = useId();

  function close() {
    setCredential("");
    setOpen(false);
  }

  function submit() {
    const next = credential.trim();
    if (!next) return;
    updateApiKey.mutate(
      { keyId: apiKeyId, credential: next },
      {
        onSuccess: () => {
          toast.success(translateUi("Credential replaced"));
          close();
        },
        onError: (error) =>
          toast.error(
            translateErrorMessage(error instanceof ApiError
              ? error.message
              : "Could not replace the credential."),
          ),
      },
    );
  }

  if (!open)
    return (
      <div className="flex items-center gap-3">
        <div className="min-w-0 flex-1">
          <p className="type-secondary-emphasis text-faint">{translateUi("Secret")}</p>
          <p id={hintId} className="type-body text-muted-foreground">{translateUi("Paste a new secret to replace the stored one.")}</p>
        </div>
        <AssistantButton variant="quiet" aria-describedby={hintId} onClick={() => setOpen(true)}>
          {translateUi("Replace")}
        </AssistantButton>
      </div>
    );
  return (
    <div className="space-y-2.5">
      <Label className="block text-faint">
        {translateUi("New credential")}
        <input
          type="password"
          autoFocus
          autoComplete="off"
          className={cn(ASSISTANT_FIELD, "mt-1.5 h-10 py-0")}
          value={credential}
          onChange={(event) => setCredential(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter") {
              event.preventDefault();
              submit();
            }
          }}
          placeholder={translateUi("Paste the new secret")}
        />
      </Label>
      <div className="flex items-center justify-end gap-2">
        <AssistantButton variant="text" disabled={updateApiKey.isPending} onClick={close}>
          {translateUi("Cancel")}
        </AssistantButton>
        {credential ? (
          <AssistantButton
            size="sm"
            disabled={!credential.trim()}
            isLoading={updateApiKey.isPending}
            onClick={submit}
          >{translateUi("Save")}</AssistantButton>
        ) : null}
      </div>
    </div>
  );
}

/** Inline credential replacement — the one rotation path a plugin user needs,
 *  kept in this modal so managing a connection never leaves it. */
function ReplaceCredential({ apiKeyId }: { readonly apiKeyId: string }) {
  useUiTranslation();
  const [open, setOpen] = useState(false);
  const [credential, setCredential] = useState("");
  const updateApiKey = useUpdateExternalApiKey();

  function submit() {
    const next = credential.trim();
    if (!next) return;
    updateApiKey.mutate(
      { keyId: apiKeyId, credential: next },
      {
        onSuccess: () => {
          toast.success(translateUi("Credential replaced"));
          setCredential("");
          setOpen(false);
        },
        onError: (error) =>
          toast.error(
            translateErrorMessage(error instanceof ApiError
              ? error.message
              : "Could not replace the credential."),
          ),
      },
    );
  }

  if (!open)
    return (
      <GroupedList footer={translateUi("Paste a new secret to replace the stored one.")}>
        <GroupedRow asChild interactive>
          <button type="button" onClick={() => setOpen(true)}>{translateUi("Replace")}</button>
        </GroupedRow>
      </GroupedList>
    );
  return (
    <div>
      <GroupedList title={translateUi("Replace credential")}>
        <GroupedRow>
          <Label className="w-full text-text-tertiary">{translateUi("New credential")}<GroupedInput
              type="password"
              autoFocus
              value={credential}
              onChange={(event) => setCredential(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault();
                  submit();
                }
              }}
              placeholder={translateUi("New credential")}
            />
          </Label>
        </GroupedRow>
        {!credential && (
          <GroupedRow asChild interactive>
            <button type="button" onClick={() => setOpen(false)}>{translateUi("Cancel")}</button>
          </GroupedRow>
        )}
      </GroupedList>
      {credential && (
        <GroupedSaveBar>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            disabled={updateApiKey.isPending}
            onClick={() => {
              setCredential("");
              setOpen(false);
            }}
          >{translateUi("Cancel")}</Button>
          <Button
            type="button"
            variant="primary"
            size="sm"
            disabled={!credential.trim()}
            isLoading={updateApiKey.isPending}
            onClick={submit}
          >{translateUi("Save")}</Button>
        </GroupedSaveBar>
      )}
    </div>
  );
}

/**
 * One connection's full management surface. Rendered once per credential, so a
 * service with several connections shows them stacked in the same modal rather
 * than making the user pick one first.
 */
function ConnectionPanel({
  keyId,
  showLabel,
  onRevoked,
  presentation,
  actionsTarget,
}: {
  readonly keyId: string;
  /** Multi-connection cards head each panel with its credential label. */
  readonly showLabel: boolean;
  readonly onRevoked: () => void;
  readonly presentation: "dialog" | "panel";
  /** Side panel with one connection: its actions render in the panel footer. */
  readonly actionsTarget: HTMLElement | null;
}) {
  useUiTranslation();
  const { data: key, isLoading, error, refetch } = useKey(keyId);
  const { data: catalogEntry } = useCatalogEntry(
    key?.catalog_service_slug ?? null,
  );
  const updateKey = useUpdateKey();
  const deleteKey = useDeleteKey();
  const [confirmingRevoke, setConfirmingRevoke] = useState(false);
  const [reconnectOpen, setReconnectOpen] = useState(false);
  const [cascadeDetails, setCascadeDetails] =
    useState<GrantCascadeDetails | null>(null);
  const checkNow = useCredentialCheckNow(keyId);

  function toggleActive(nextActive: boolean) {
    if (!key) return;
    updateKey.mutate(
      { keyId: key.id, is_active: nextActive },
      {
        onSuccess: () =>
          toast.success(
            translateUi(nextActive ? "Connection enabled" : "Connection disabled"),
          ),
        onError: () => toast.error(translateErrorMessage("Could not update the connection.")),
      },
    );
  }

  function revoke(
    input:
      | string
      | { keyId: string; cascadeGrant?: boolean; grantScope?: "token" },
  ) {
    if (!key) return;
    deleteKey.mutate(input, {
      onSuccess: (response) => {
        toast.success(
          translateUi(response?.upstream_revocation_scheduled === true
            ? "Removed from NyxID. Upstream revocation scheduled."
            : "Removed from NyxID. Upstream revocation is not confirmed."),
        );
        setCascadeDetails(null);
        // A service with other connections keeps the modal open on what's
        // left, so the confirmation has to be disarmed explicitly — otherwise
        // it lingers over a connection that no longer exists.
        setConfirmingRevoke(false);
        onRevoked();
      },
      onError: (mutationError) => {
        const details =
          mutationError instanceof ApiError
            ? parseGrantCascadeDetails(mutationError.errorResponse)
            : null;
        if (details) {
          setCascadeDetails(details);
          setConfirmingRevoke(false);
          return;
        }
        toast.error(translateErrorMessage("Could not delete the connection."));
      },
    });
  }

  if (isLoading) {
    return (
      <div className="flex h-40 items-center justify-center">
        <Loader2 className="h-4 w-4 animate-spin text-text-tertiary" />
      </div>
    );
  }

  if (error || !key) {
    return (
      <div className="flex h-40 flex-col items-center justify-center gap-3 text-center">
        <p className="text-14 text-muted-foreground">{translateUi("Couldn't load this connection.")}</p>
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => void refetch()}
        >{translateUi("Try again")}</Button>
      </div>
    );
  }

  const grantedScopes = key.granted_scopes ?? null;
  const modifiable = canModifyKey(key);
  const statusMeta = credentialStatusMeta(key.status, key);
  const revokesGrant =
    key.revocation?.revokes_grant ??
    catalogEntry?.revocation?.revokes_grant ??
    false;
  const providerName =
    catalogEntry?.name ?? key.catalog_service_name ?? "provider";
  const reconnectable = canReconnect(key, catalogEntry);
  const panel = presentation === "panel";
  // The side panel puts the connection's actions in buttons: the fix first,
  // the full settings page next, and Delete apart at the end.
  const verification = credentialVerificationMeta(key);
  const canCheckNow = Boolean(modifiable && key.credential_verification?.can_check);
  const panelActions = (
    <>
      {canCheckNow ? (
        <AssistantButton size="sm" isLoading={checkNow.busy} onClick={() => void checkNow.check()}>
          {checkNow.busy ? translateUi("Checking…") : translateUi("Check now")}
        </AssistantButton>
      ) : null}
      {reconnectable ? (
        <AssistantButton size="sm" onClick={() => setReconnectOpen(true)}>
          {key.credential_missing ? translateUi("Reconnect") : reconnectLabel(key.status)}
        </AssistantButton>
      ) : null}
      <AssistantButton variant="quiet" asChild>
        <Link to="/keys/$keyId" params={{ keyId: key.id }}>{translateUi("Advanced settings")}</Link>
      </AssistantButton>
      {modifiable ? (
        <AssistantButton variant="deny" className="ml-auto" onClick={() => setConfirmingRevoke(true)}>
          {translateUi("Delete")}
        </AssistantButton>
      ) : null}
    </>
  );

  const problemNote = key.credential_missing ? (
    <p className="type-body text-ask">{translateUi("The stored credential is missing. Reconnect or delete this service.")}</p>
  ) : !verification && isProblemStatus(key.status) ? (
    <div className="space-y-1">
      <p className={cn("type-body", statusMeta.variant === "destructive" ? "text-stop" : "text-ask")}>
        {translateUi(statusMeta.tooltip)}
      </p>
      {key.error_message ? <p className="break-words type-body text-muted-foreground">{key.error_message}</p> : null}
    </div>
  ) : null;

  const panelBody = (
    <div className="space-y-4">
      {showLabel ? <h3 className="break-words type-card-title text-foreground">{key.label}</h3> : null}
      <PanelStatus label={translateUi(statusMeta.label)} tone={panelTone(statusMeta.variant)} />
      {problemNote}
      {verification && !key.credential_missing ? (
        <div className="space-y-1">
          <p className="type-body text-muted-foreground">{translateUi(verification.tooltip)}</p>
          {key.credential_verification?.reason_code ? (
            <p className="type-secondary text-faint">
              {translateUi("Check result")}: <code>{key.credential_verification.reason_code}</code>
            </p>
          ) : null}
          {checkNow.failed ? (
            <p role="alert" className="type-body text-stop">{translateUi("Could not check the credential. Try again in a moment.")}</p>
          ) : null}
        </div>
      ) : null}
      <dl className="space-y-4">
        {showLabel || key.credential_missing ? (
          <PanelField label={translateUi("Credential")}>
            {key.credential_missing
              ? translateUi("Missing - reconnect or delete")
              : key.credential_type.replaceAll("_", " ")}
          </PanelField>
        ) : null}
        {grantedScopes && grantedScopes.length > 0 ? (
          <PanelField label={translateUi("Scopes")}>{grantedScopes.join(" · ")}</PanelField>
        ) : null}
        {key.proxy_url ? (
          <PanelField label={translateUi("Proxy URL")}>
            <span className="flex items-start gap-2">
              <span className="min-w-0 break-all">{key.proxy_url}</span>
              <AssistantButton
                variant="text"
                size="icon"
                className="-my-1 size-7 shrink-0 text-faint"
                aria-label={translateUi("Copy proxy URL")}
                onClick={() => {
                  void navigator.clipboard?.writeText(key.proxy_url ?? "");
                  toast.success(translateUi("Proxy URL copied"));
                }}
              >
                <Copy aria-hidden />
              </AssistantButton>
            </span>
          </PanelField>
        ) : null}
        <PanelField label={translateUi("Last used")}>
          {key.last_used_at ? formatDate(key.last_used_at) : translateUi("Never")}
        </PanelField>
      </dl>
      {modifiable ? (
        <div className="flex items-center gap-3 border-t border-line pt-4">
          <div className="min-w-0 flex-1">
            <p className="type-row-title text-foreground">{translateUi("Enabled")}</p>
            <p className="type-secondary text-faint">
              {translateUi("Disable to stop the assistant using this connection. Your credential is kept — you can enable it again any time.")}
            </p>
          </div>
          <TunedSwitch
            checked={key.is_active}
            disabled={
              updateKey.isPending ||
              (Boolean(key.credential_missing) && !key.is_active)
            }
            onCheckedChange={toggleActive}
            aria-label={translateUi("Toggle connection enabled")}
          />
        </div>
      ) : (
        <p className="border-t border-line pt-4 type-secondary text-faint">{readOnlyReason(key)}</p>
      )}
      {modifiable && canReplaceCredential(key) && !key.credential_missing ? (
        <div className="border-t border-line pt-4">
          <PanelReplaceCredential apiKeyId={key.api_key_id as string} />
        </div>
      ) : null}
      {actionsTarget ? createPortal(panelActions, actionsTarget) : (
        <div className="flex flex-wrap items-center gap-2 pt-1">{panelActions}</div>
      )}
    </div>
  );

  return (
    <>
      {panel ? panelBody : (
      <div className="space-y-6">
        <GroupedList
          title={showLabel ? key.label : undefined}
          footer={
            <>
              {key.credential_missing ? (
                <p className="text-warning">{translateUi("The stored credential is missing. Reconnect or delete this service.")}</p>
              ) : isProblemStatus(key.status) ? (
                <>
                  <p
                    className={
                      statusMeta.variant === "destructive"
                        ? "workspace-status-destructive"
                        : "text-warning"
                    }
                  >
                    {translateUi(statusMeta.tooltip)}
                  </p>
                  {key.error_message ? (
                    <p className="break-words">{key.error_message}</p>
                  ) : null}
                </>
              ) : null}
              {modifiable ? (
                <p>{translateUi("Disable to stop the assistant using this connection. Your credential is kept — you can enable it again any time.")}</p>
              ) : (
                <p>{readOnlyReason(key)}</p>
              )}
            </>
          }
        >
          <DetailRow label={translateUi("Status")}>{translateUi(statusMeta.label)}</DetailRow>
          <DetailRow label={translateUi("Credential")}>
            {key.credential_missing
              ? translateUi("Missing - reconnect or delete")
              : key.credential_type.replaceAll("_", " ")}
          </DetailRow>
          {grantedScopes && grantedScopes.length > 0 ? (
            <DetailRow label={translateUi("Scopes")}>
              <span className="break-words">{grantedScopes.join(" · ")}</span>
            </DetailRow>
          ) : null}
          {key.proxy_url ? (
            <DetailRow label={translateUi("Proxy URL")}>
              <span className="inline-flex max-w-full items-start gap-2">
                <span className="min-w-0 break-all text-right text-13">
                  {key.proxy_url}
                </span>
                <button
                  type="button"
                  data-icon-button=""
                  aria-label={translateUi("Copy proxy URL")}
                  onClick={() => {
                    void navigator.clipboard?.writeText(key.proxy_url ?? "");
                    toast.success(translateUi("Proxy URL copied"));
                  }}
                  className="text-text-tertiary hover:text-foreground"
                >
                  <Copy className="size-[1em] shrink-0" />
                </button>
              </span>
            </DetailRow>
          ) : null}
          <DetailRow label={translateUi("Last used")}>
            {key.last_used_at ? formatDate(key.last_used_at) : translateUi("Never")}
          </DetailRow>
          {modifiable ? (
            <GroupedRow
              title={translateUi("Enabled")}
              accessory={
                <Switch
                  checked={key.is_active}
                  disabled={
                    updateKey.isPending ||
                    (Boolean(key.credential_missing) && !key.is_active)
                  }
                  onCheckedChange={toggleActive}
                  aria-label={translateUi("Toggle connection enabled")}
                />
              }
            />
          ) : null}
          {reconnectable ? (
            <GroupedRow asChild interactive>
              <button type="button" onClick={() => setReconnectOpen(true)}>
                {key.credential_missing
                  ? translateUi("Reconnect")
                  : reconnectLabel(key.status)}
              </button>
            </GroupedRow>
          ) : null}
        </GroupedList>
        <CredentialCheck connection={key} canManage={modifiable} />
        {modifiable && canReplaceCredential(key) && !key.credential_missing ? (
          <ReplaceCredential apiKeyId={key.api_key_id as string} />
        ) : null}
        <GroupedList>
          <GroupedRow asChild interactive>
            <Link to="/keys/$keyId" params={{ keyId: key.id }}>
              <span className="flex-1">{translateUi("Advanced settings")}</span>
              <ExternalLink
                aria-hidden
                className="size-[1.125em] text-text-tertiary"
              />
            </Link>
          </GroupedRow>
          {modifiable ? (
            <GroupedRow asChild interactive className="text-destructive">
              <button
                type="button"
                onClick={() => setConfirmingRevoke(true)}
              >{translateUi("Delete")}</button>
            </GroupedRow>
          ) : null}
        </GroupedList>
      </div>
      )}
      {/* Confirmation is a modal, not an inline swap in the footer: the
          grant-revoking copy is a full sentence about de-authorizing an
          upstream account, and rendered in-card it read as an error the app
          had raised rather than a step the user had just triggered. */}
      {confirmingRevoke && (
        <DeleteConnectionDialog
          providerName={providerName}
          connectionLabel={showLabel ? key.label : null}
          revokesGrant={revokesGrant}
          isPending={deleteKey.isPending}
          onConfirm={() => revoke(key.id)}
          onCancel={() => setConfirmingRevoke(false)}
        />
      )}
      {cascadeDetails && (
        <GrantCascadeDialog
          details={cascadeDetails}
          isPending={deleteKey.isPending}
          onCascade={() => revoke({ keyId: key.id, cascadeGrant: true })}
          onRemoveOnly={() => revoke({ keyId: key.id, grantScope: "token" })}
          onCancel={() => setCascadeDetails(null)}
        />
      )}
      {/* The same dialog the Studio page and assistant connect cards use for
          re-authorization, so every reconnect entry point runs one flow.
          Mounted only while open: a service with several connections renders
          one panel each, and an idle wizard per panel would run its hooks for
          a flow the user never started. */}
      {reconnectOpen && (
        <AddKeyDialog open onOpenChange={setReconnectOpen} reconnectKey={key} />
      )}
    </>
  );
}

/**
 * Connection management for the assistant Plugins surface. Everything a plugin
 * user needs lives in this one modal — including every credential behind a
 * service, stacked rather than staged behind a picker. Deep service config
 * (endpoint, routing, headers, node setup) stays on the Studio key page, one
 * click away per connection.
 */
export function ManageConnectionModal({
  keyIds,
  serviceName,
  iconSlug,
  iconUrl,
  onClose,
  presentation = "dialog",
  subtitle,
}: {
  readonly keyIds: readonly string[];
  readonly serviceName: string;
  readonly iconSlug?: string | null;
  /** Uploaded icon; preferred over the slug glyph when present. */
  readonly iconUrl?: string | null;
  readonly onClose: () => void;
  /** "panel" opens a right side panel (Plugins); "dialog" a centred modal (chat). */
  readonly presentation?: "dialog" | "panel";
  /** Side panel only: the line under the name for a single connection. */
  readonly subtitle?: string;
}) {
  useUiTranslation();
  const multiple = keyIds.length > 1;
  const [footer, setFooter] = useState<HTMLDivElement | null>(null);

  if (presentation === "panel") {
    return (
      <PluginSidePanel
        onOpenChange={(next) => (next ? undefined : onClose())}
        icon={
          <span className={PLUGIN_ICON_TILE}>
            {iconSlug || iconUrl ? (
              <ServiceIcon slug={iconSlug} iconUrl={iconUrl} size="md" />
            ) : (
              connectorInitial(serviceName)
            )}
          </span>
        }
        title={serviceName}
        description={
          multiple
            ? translateUi("{{count}} connections", { count: keyIds.length })
            : subtitle ?? translateUi("Manage the credentials this service is connected with.")
        }
        descriptionHidden={!multiple && !subtitle}
        footerRef={multiple ? undefined : setFooter}
        footer={
          multiple ? (
            <AssistantButton variant="quiet" onClick={onClose}>{translateUi("Done")}</AssistantButton>
          ) : undefined
        }
      >
        <div className="space-y-8">
          {keyIds.map((keyId) => (
            <ConnectionPanel
              key={keyId}
              keyId={keyId}
              showLabel={multiple}
              presentation="panel"
              actionsTarget={multiple ? null : footer}
              onRevoked={multiple ? () => undefined : onClose}
            />
          ))}
        </div>
      </PluginSidePanel>
    );
  }

  return (
    <Dialog open onOpenChange={(next) => (next ? undefined : onClose())}>
      <DialogContent className="bg-background md:max-w-md">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2.5">
            <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-md bg-muted type-body-strong text-muted-foreground">
              {iconSlug || iconUrl ? (
                <BrandIcon slug={iconSlug} iconUrl={iconUrl} size="md" />
              ) : (
                connectorInitial(serviceName)
              )}
            </span>
            <span className="min-w-0 truncate">{serviceName}</span>
            {multiple && (
              <span className="type-secondary text-text-tertiary">
                {keyIds.length}{translateUi(" connections")}</span>
            )}
          </DialogTitle>
          <DialogDescription className="sr-only">{translateUi("Manage the credentials this service is connected with.")}</DialogDescription>
        </DialogHeader>

        <div className="space-y-6 pb-5 md:pb-0">
          {keyIds.map((keyId) => (
            <div key={keyId} className="space-y-6">
              <ConnectionPanel
                keyId={keyId}
                showLabel={multiple}
                presentation="dialog"
                actionsTarget={null}
                // Revoking the last connection empties the modal, so close it;
                // with others left, the card stays open on what remains.
                onRevoked={multiple ? () => undefined : onClose}
              />
            </div>
          ))}
        </div>
      </DialogContent>
    </Dialog>
  );
}
