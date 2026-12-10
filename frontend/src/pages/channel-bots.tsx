import { channelDeleteMessage } from "./channel-bot-detail.helpers";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useChannelPlatformViews } from "@/hooks/use-channel-platforms";
import { useState } from "react";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { ChannelBotSetup } from "@/components/channels/channel-bot-setup";
import { CreateDeviceChannelDialog } from "@/components/channels/create-device-channel-dialog";
import { DeviceChannelsSection } from "@/components/channels/device-channels-section";
import { LoadingSkeleton } from "@/components/channels/channel-loading-skeleton";
import { TelegramClaimPage } from "@/pages/telegram-claim";
import { useTelegramNewConfiguration } from "@/hooks/use-telegram-new";
import { useChannelBots, useDeleteChannelBot } from "@/hooks/use-channel-bots";
import { useOrgs } from "@/hooks/use-orgs";
import { useAuthStore } from "@/stores/auth-store";
import { ApiError } from "@/lib/api-client";
import { channelDeletionNote } from "@/lib/channel-platforms";
import { formatDate } from "@/lib/utils";
import { ErrorBanner } from "@/components/shared/error-banner";
import { PageHeader } from "@/components/shared/page-header";
import { OrgScopeSelect } from "@/components/shared/org-scope-select";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { Check, Trash2 } from "lucide-react";
import { RobotIcon } from "@/components/icons/empty-state";
import { AddCtaButton } from "@/components/shared/add-cta-button";
import { type ViewMode, ViewToggle, useViewMode } from "@/components/shared/view-toggle";
import { toast } from "sonner";
import type {
  ChannelBotItem,
  ChannelBotStatus,
  ChannelPlatform,
} from "@/types/channels";

function statusBadgeVariant(
  status: ChannelBotStatus,
): "success" | "warning" | "destructive" | "secondary" {
  switch (status) {
    case "active":
      return "success";
    case "pending":
    case "pending_webhook":
      return "warning";
    case "failed":
      return "destructive";
    case "invalid":
      return "secondary";
    default:
      return "secondary";
  }
}


function DiscordGatewayStatus({ state }: { readonly state?: string }) {
  useUiTranslation();
  return (
    <span className="inline-flex items-center gap-1 text-muted-foreground">
      {state === "connected" && <Check className="h-3 w-3 text-success" />}
      {state ? translateUi("Gateway {{value1}}", { value1: state }) : translateUi("Gateway")}
    </span>
  );
}

function BotRow({
  bot,
  ownerLabel,
  onDelete,
}: {
  readonly bot: ChannelBotItem;
  readonly ownerLabel?: string;
  readonly onDelete: (id: string) => void;
}) {
  useUiTranslation();
  const navigate = useNavigate();
  const catalog = useChannelPlatformViews();
  const { getPlatform } = catalog;

  return (
    <TableRow
      className="cursor-pointer hover:bg-overlay"
      onClick={() => void navigate({ to: "/channel-bots/$botId", params: { botId: bot.id } })}
    >
      <TableCell>
        <Badge variant="secondary">{getPlatform(bot.platform).label}</Badge>
      </TableCell>
      <TableCell className="text-14">
        {bot.platform_bot_username || "-"}
      </TableCell>
      <TableCell className="font-normal">{bot.label}</TableCell>
      {ownerLabel && <TableCell className="text-14 text-muted-foreground">{ownerLabel}</TableCell>}
      <TableCell>
        <Badge variant={statusBadgeVariant(bot.status)}>
          {translateUi(bot.status.split("_").map((w) => w.charAt(0).toUpperCase() + w.slice(1)).join(" "))}
        </Badge>
      </TableCell>
      <TableCell>
        {bot.platform === "discord" ? <span className="text-13"><DiscordGatewayStatus state={bot.gateway_state} /></span> : getPlatform(bot.platform).webhookIngestion === false ? <span className="text-13 text-muted-foreground">{translateUi("Polling")}</span> : bot.webhook_registered ? (
          <div className="flex items-center gap-1 text-13 text-muted-foreground">
            <Check className="h-3 w-3 text-success" />{translateUi("Registered")}</div>
        ) : (
          <span className="text-13 text-muted-foreground">{translateUi("Not registered")}</span>
        )}
      </TableCell>
      <TableCell className="text-14 text-muted-foreground">
        {formatDate(bot.created_at)}
      </TableCell>
      <TableCell className="w-[60px]">
        <Button
          variant="ghost"
          size="icon"
          className="h-8 w-8"
          aria-label={translateUi("Delete {{value1}}", { value1: bot.label })}
          onClick={(e) => {
            e.stopPropagation();
            onDelete(bot.id);
          }}
        >
          <Trash2 className="h-4 w-4 text-destructive" />
        </Button>
      </TableCell>
    </TableRow>
  );
}

function BotCard({
  bot,
  ownerLabel,
  onDelete,
}: {
  readonly bot: ChannelBotItem;
  readonly ownerLabel?: string;
  readonly onDelete: (id: string) => void;
}) {
  useUiTranslation();
  const navigate = useNavigate();
  const catalog = useChannelPlatformViews();
  const { getPlatform } = catalog;

  return (
    <div
      role="button"
      tabIndex={0}
      onClick={() => void navigate({ to: "/channel-bots/$botId", params: { botId: bot.id } })}
      onKeyDown={(e) => { if (e.key === "Enter") void navigate({ to: "/channel-bots/$botId", params: { botId: bot.id } }); }}
      className="relative rounded-xl border border-border/50 bg-card p-4 transition-colors hover:bg-overlay cursor-pointer"
    >
      <div className="absolute right-3 top-3" onClick={(e) => e.stopPropagation()} onKeyDown={(e) => e.stopPropagation()}>
        <Button
          variant="ghost"
          size="icon"
          className="h-7 w-7"
          aria-label={translateUi("Delete {{value1}}", { value1: bot.label })}
          onClick={() => onDelete(bot.id)}
        >
          <Trash2 className="h-3.5 w-3.5 text-destructive" />
        </Button>
      </div>
      <p className="pr-10 type-card-title text-foreground truncate">{bot.label}</p>
      <p className="text-13 text-muted-foreground">{bot.platform_bot_username || translateUi("No username")}</p>
      <div className="mt-2 flex flex-wrap gap-1.5">
        {ownerLabel && <Badge variant="secondary">{ownerLabel}</Badge>}
        <Badge variant="secondary">{getPlatform(bot.platform).label}</Badge>
        <Badge variant={statusBadgeVariant(bot.status)}>
          {translateUi(bot.status.split("_").map((w) => w.charAt(0).toUpperCase() + w.slice(1)).join(" "))}
        </Badge>
      </div>
      <div className="mt-3 flex flex-wrap gap-x-4 gap-y-1 text-13 text-muted-foreground">
        {bot.platform === "discord" ? <DiscordGatewayStatus state={bot.gateway_state} /> : <span>{getPlatform(bot.platform).webhookIngestion === false ? translateUi("Polling") : bot.webhook_registered ? translateUi("Webhook registered") : translateUi("No webhook")}</span>}
        <span>{formatDate(bot.created_at)}</span>
      </div>
    </div>
  );
}

function BotsTable({
  bots,
  showOwner,
  onDelete,
  viewMode,
}: {
  readonly bots: readonly ChannelBotItem[];
  readonly showOwner: boolean;
  readonly onDelete: (id: string) => void;
  readonly viewMode: ViewMode;
}) {
  useUiTranslation();
  const { data: orgs } = useOrgs();
  const userId = useAuthStore((state) => state.user?.id);
  const ownerLabels = new Map(orgs?.map((org) => [org.id, org.display_name || org.id]));
  function ownerLabel(bot: ChannelBotItem) {
    if (!showOwner) return undefined;
    return bot.user_id === userId ? translateUi("User") : ownerLabels.get(bot.user_id) ?? bot.user_id;
  }

  return (
    <>
      {/* Mobile card view (always cards) */}
      <div className="flex flex-col gap-3 md:hidden">
        {bots.map((bot) => (
          <BotCard key={bot.id} bot={bot} ownerLabel={ownerLabel(bot)} onDelete={onDelete} />
        ))}
      </div>

      {/* Desktop grid view */}
      {viewMode === "grid" && (
        <div className="hidden md:grid gap-4 md:grid-cols-2 lg:grid-cols-3">
          {bots.map((bot) => (
            <BotCard key={bot.id} bot={bot} ownerLabel={ownerLabel(bot)} onDelete={onDelete} />
          ))}
        </div>
      )}

      {/* Desktop table view */}
      {viewMode === "table" && (
        <div className="hidden md:block rounded-xl border border-border/50 bg-card overflow-hidden">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>{translateUi("Platform")}</TableHead>
                <TableHead>{translateUi("Bot Username")}</TableHead>
                <TableHead>{translateUi("Label")}</TableHead>
                {showOwner && <TableHead>{translateUi("Scope")}</TableHead>}
                <TableHead>{translateUi("Status")}</TableHead>
                <TableHead>{translateUi("Ingestion")}</TableHead>
                <TableHead>{translateUi("Created")}</TableHead>
                <TableHead className="w-[60px]">{translateUi("Actions")}</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {bots.map((bot) => (
                <BotRow key={bot.id} bot={bot} ownerLabel={ownerLabel(bot)} onDelete={onDelete} />
              ))}
            </TableBody>
          </Table>
        </div>
      )}
    </>
  );
}

function EmptyState() {
  useUiTranslation();
  return (
    <div className="flex flex-col items-center justify-center gap-1 py-12 text-center">
      <RobotIcon className="h-64 w-64 text-muted-foreground" />
      <div className="space-y-1">
        <p className="type-row-title text-muted-foreground">{translateUi("No channel bots yet")}</p>
        <p className="text-13 text-muted-foreground">{translateUi("Add a messaging platform bot to relay conversations to your AI agents.")}</p>
      </div>
    </div>
  );
}

function DeleteBotDialog({
  botId,
  deletionNote,
  onClose,
}: {
  readonly botId: string | null;
  readonly deletionNote?: string;
  readonly onClose: () => void;
}) {
  useUiTranslation();
  const deleteMutation = useDeleteChannelBot();

  async function handleDelete() {
    if (!botId) return;
    try {
      const result = await deleteMutation.mutateAsync(botId);
      const message = channelDeleteMessage(result);
      if (result?.webhook_cleanup === "failed") toast.warning(message);
      else toast.success(message);
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError ? err.message : "Failed to delete bot"),
      );
    } finally {
      onClose();
    }
  }

  return (
    <Dialog open={botId !== null} onOpenChange={() => onClose()}>
      <DialogContent className="md:max-w-md">
        <DialogHeader>
          <DialogTitle>{translateUi("Delete Channel Bot")}</DialogTitle>
          <DialogDescription>{translateUi("This deletes the NyxID connection and its conversation routes. The bot remains on the messaging platform. Reconnecting requires assigning its agents again.")}{deletionNote && <> {translateUi(deletionNote)}</>}
          </DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>{translateUi("Cancel")}</Button>
          <Button
            variant="destructive"
            onClick={() => void handleDelete()}
            disabled={deleteMutation.isPending}
          >
            {deleteMutation.isPending ? translateUi("Deleting...") : translateUi("Delete")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function ChannelBotsList() {
  useUiTranslation();
  const catalog = useChannelPlatformViews();
  const { getPlatform } = catalog;
  const navigate = useNavigate();
  const telegram = useTelegramNewConfiguration(undefined, false);
  const search = useSearch({ strict: false }) as { connect?: ChannelPlatform; label?: string; target_org_id?: string; request_id?: string };
  const [scope, setScope] = useState<string | null>(search.target_org_id ?? "all");
  const scopeOrgId = scope === "all" ? null : scope;
  const [deviceOrgId, setDeviceOrgId] = useState<string | null>(search.target_org_id ?? null);
  const { data: bots, isLoading, error, refetch } = useChannelBots(
    scope === "all" ? { scope: "all" } : scope === null ? { scope: "user" } : { orgId: scopeOrgId },
  );
  const [createOpen, setCreateOpen] = useState(Boolean(search.connect));
  const [previousConnect, setPreviousConnect] = useState(search.connect);
  const [createDeviceOpen, setCreateDeviceOpen] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<string | null>(null);
  const deletingBot = bots?.find((bot) => bot.id === deleteTarget);
  const [viewMode, setViewMode] = useViewMode("channel-bots");

  if (search.connect !== previousConnect) {
    setPreviousConnect(search.connect);
    if (search.connect) setCreateOpen(true);
  }

  function changeCreateOpen(open: boolean) {
    setCreateOpen(open);
    if (!open && search.connect) {
      void navigate({ to: "/channel-bots", search: { ...search, connect: undefined }, replace: true });
    }
  }

  return (
    <div className="space-y-8">
      <PageHeader
        title={translateUi("Channel Bots")}
        description={translateUi("Manage messaging platform bots for agent relay.")}
        actions={
          <div className="flex flex-wrap items-center gap-2 sm:gap-3">
            <span className="text-13 text-muted-foreground">{translateUi("Scope")}</span>
            <div className="w-36 sm:w-48">
              <OrgScopeSelect value={scope} onChange={setScope} allowAll personalLabel={translateUi("User")} />
            </div>
            <ViewToggle viewMode={viewMode} onViewModeChange={setViewMode} />
            <Button variant="outline" asChild>
              <Link to="/channel-bots/connect">{translateUi("Setup links")}</Link>
            </Button>
            <AddCtaButton label={translateUi("Add Bot")} onClick={() => setCreateOpen(true)} />
          </div>
        }
      />

      {telegram.data?.request && (
        <div className="flex flex-col gap-3 rounded-xl border border-primary/30 bg-primary/5 p-4 sm:flex-row sm:items-center sm:justify-between">
          <div className="min-w-0 space-y-1">
            <p className="type-row-title">{translateUi("Telegram setup in progress")}</p>
            <p className="break-words text-13 text-muted-foreground">{translateUi("Continue setting up ")}{telegram.data.request.label}{translateUi(" from your saved step.")}</p>
          </div>
          <Button variant="outline" onClick={() => void navigate({ to: "/channel-bots", search: { connect: "telegram-new", request_id: telegram.data?.request?.id }, replace: true })}>{translateUi("Resume Telegram setup")}</Button>
        </div>
      )}

      {isLoading ? (
        <LoadingSkeleton />
      ) : error ? (
        <ErrorBanner message={translateUi("Failed to load channel bots. Please try again.")} onRetry={refetch} />
      ) : !bots || bots.length === 0 ? (
        <EmptyState />
      ) : (
        <BotsTable bots={bots} showOwner={scope === "all"} onDelete={setDeleteTarget} viewMode={viewMode} />
      )}

      <DeviceChannelsSection
        orgId={deviceOrgId}
        onScopeChange={setDeviceOrgId}
        onAdd={() => setCreateDeviceOpen(true)}
        viewMode={viewMode}
      />

      {createOpen && <ChannelBotSetup
        open={createOpen}
        onOpenChange={changeCreateOpen}
        defaultOrgId={search.connect ? search.target_org_id ?? null : scopeOrgId}
        defaultPlatform={search.connect}
        defaultLabel={search.label}
      />}
      <CreateDeviceChannelDialog
        open={createDeviceOpen}
        onOpenChange={setCreateDeviceOpen}
        defaultOrgId={deviceOrgId}
      />
      <DeleteBotDialog botId={deleteTarget} deletionNote={deletingBot && channelDeletionNote(deletingBot, getPlatform(deletingBot.platform).deletionNote)} onClose={() => setDeleteTarget(null)} />
    </div>
  );
}

export function ChannelBotsPage() {
  useUiTranslation();
  const search = useSearch({ strict: false }) as { connect?: ChannelPlatform; claim_entry?: boolean };
  return search.claim_entry ? <TelegramClaimPage /> : <ChannelBotsList />;
}
