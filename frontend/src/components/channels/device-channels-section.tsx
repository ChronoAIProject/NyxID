import { useUiTranslation, translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useMemo } from "react";
import { useChannelConversations, useDeleteChannelConversation } from "@/hooks/use-channel-conversations";
import { ApiError } from "@/lib/api-client";
import { formatDate } from "@/lib/utils";
import { AddCtaButton } from "@/components/shared/add-cta-button";
import { OrgScopeSelect } from "@/components/shared/org-scope-select";
import type { ViewMode } from "@/components/shared/view-toggle";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { SmartSpeakerIcon } from "@/components/icons/empty-state";
import { Copy, Trash2 } from "lucide-react";
import { toast } from "sonner";
import type { ChannelConversationItem } from "@/types/channels";
import { LoadingSkeleton } from "./channel-loading-skeleton";

function DeviceChannelCard({
  conversation,
  onDelete,
}: {
  readonly conversation: ChannelConversationItem;
  readonly onDelete: (id: string) => void;
}) {
  useUiTranslation();
  async function copyRowId() {
    try {
      await navigator.clipboard.writeText(conversation.id);
      toast.success(translateUi("Channel ID copied"));
    } catch {
      toast.error(translateErrorMessage("Could not copy — your browser blocked clipboard access"));
    }
  }

  return (
    <div className="relative rounded-xl border border-border/50 bg-card p-4">
      <div className="absolute right-3 top-3">
        <Button
          variant="ghost"
          size="icon"
          className="h-7 w-7"
          onClick={() => onDelete(conversation.id)}
        >
          <Trash2 className="h-3.5 w-3.5 text-destructive" />
        </Button>
      </div>
      <p className="pr-10 type-card-title text-foreground truncate">
        {conversation.platform_conversation_id}
      </p>
      <div className="mt-1 flex items-center gap-2">
        <code className="font-mono text-14 text-muted-foreground" title={conversation.id}>
          {conversation.id.slice(0, 8)}…
        </code>
        <Button
          variant="ghost"
          size="icon"
          className="h-5 w-5"
          onClick={() => void copyRowId()}
          title={translateUi("Copy full channel ID")}
        >
          <Copy className="h-2.5 w-2.5 text-muted-foreground" />
        </Button>
      </div>
      <div className="mt-2 flex flex-wrap gap-1.5">
        <Badge variant="secondary">{conversation.platform_conversation_type}</Badge>
        <Badge variant={conversation.is_active ? "success" : "secondary"}>
          {conversation.is_active ? translateUi("Active") : translateUi("Inactive")}
        </Badge>
      </div>
      <div className="mt-3 flex flex-wrap gap-x-4 gap-y-1 text-13 text-muted-foreground">
        <span>{translateUi("Agent: ")}{conversation.agent_api_key_id.slice(0, 8)}…</span>
        <span>{formatDate(conversation.created_at)}</span>
      </div>
    </div>
  );
}

function DeviceChannelRow({
  conversation,
  onDelete,
}: {
  readonly conversation: ChannelConversationItem;
  readonly onDelete: (id: string) => void;
}) {
  useUiTranslation();
  async function copyRowId() {
    try {
      await navigator.clipboard.writeText(conversation.id);
      toast.success(translateUi("Channel ID copied"));
    } catch {
      toast.error(translateErrorMessage("Could not copy — your browser blocked clipboard access"));
    }
  }

  return (
    <TableRow>
      <TableCell>
        <div className="flex items-center gap-2">
          <code
            className="font-mono text-14 text-muted-foreground"
            title={conversation.id}
          >
            {conversation.id.slice(0, 8)}…
          </code>
          <Button
            variant="ghost"
            size="icon"
            className="h-6 w-6"
            onClick={() => void copyRowId()}
            title={translateUi("Copy full channel ID (path parameter for /channel-events/{id})")}
          >
            <Copy className="h-3 w-3 text-muted-foreground" />
          </Button>
        </div>
      </TableCell>
      <TableCell className="text-14">
        {conversation.platform_conversation_id}
      </TableCell>
      <TableCell>
        <Badge variant="secondary">{conversation.platform_conversation_type}</Badge>
      </TableCell>
      <TableCell className="text-14 text-muted-foreground">
        {conversation.agent_api_key_id.slice(0, 8)}…
      </TableCell>
      <TableCell>
        <Badge variant={conversation.is_active ? "success" : "secondary"}>
          {conversation.is_active ? translateUi("Active") : translateUi("Inactive")}
        </Badge>
      </TableCell>
      <TableCell className="text-14 text-muted-foreground">
        {formatDate(conversation.created_at)}
      </TableCell>
      <TableCell className="w-[60px]">
        <Button
          variant="ghost"
          size="icon"
          className="h-8 w-8"
          onClick={() => onDelete(conversation.id)}
        >
          <Trash2 className="h-4 w-4 text-destructive" />
        </Button>
      </TableCell>
    </TableRow>
  );
}

export function DeviceChannelsSection({
  orgId,
  onScopeChange,
  onAdd,
  viewMode,
}: {
  readonly orgId: string | null;
  readonly onScopeChange: (orgId: string | null) => void;
  readonly onAdd: () => void;
  readonly viewMode: ViewMode;
}) {
  useUiTranslation();
  const { data: conversations, isLoading } = useChannelConversations({ orgId });
  const deleteConversation = useDeleteChannelConversation();

  // Device channels live in the same `channel_conversations` collection as
  // bot routes. Filter client-side on `platform === "device"` rather than
  // add a new server-side filter.
  const devices = useMemo(
    () => (conversations ?? []).filter((c) => c.platform === "device"),
    [conversations],
  );

  function handleDelete(id: string) {
    deleteConversation.mutate(id, {
      onSuccess: () => toast.success(translateUi("Device channel deleted")),
      onError: (err) =>
        toast.error(
          translateErrorMessage(err instanceof ApiError ? err.message : "Failed to delete"),
        ),
    });
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <div className="min-w-0">
          <h2 className="type-card-title">{translateUi("Device Channels")}</h2>
          <p className="text-14 text-muted-foreground">{translateUi("HTTP Event Gateway channels for analyzers, sensors, and other non-bot event sources.")}</p>
        </div>
        <div className="flex shrink-0 flex-wrap items-center gap-3">
          <div className="w-36 sm:w-48">
            <OrgScopeSelect value={orgId} onChange={onScopeChange} label={translateUi("Device channel scope")} />
          </div>
          <AddCtaButton label={translateUi("Add Device Channel")} onClick={onAdd} />
        </div>
      </div>

      {isLoading ? (
        <LoadingSkeleton />
      ) : devices.length === 0 ? (
        <div className="flex flex-col items-center justify-center gap-1 py-12 text-center">
          <SmartSpeakerIcon className="h-64 w-64 text-muted-foreground" />
          <div className="space-y-1">
            <p className="type-row-title text-muted-foreground">{translateUi("No device channels yet")}</p>
            <p className="text-13 text-muted-foreground">{translateUi("Create one to let devices push events into the channel relay pipeline.")}</p>
          </div>
        </div>
      ) : (
        <>
          {/* Mobile card view (always cards) */}
          <div className="flex flex-col gap-3 md:hidden">
            {devices.map((conversation) => (
              <DeviceChannelCard
                key={conversation.id}
                conversation={conversation}
                onDelete={handleDelete}
              />
            ))}
          </div>

          {/* Desktop grid view */}
          {viewMode === "grid" && (
            <div className="hidden md:grid gap-4 md:grid-cols-2 lg:grid-cols-3">
              {devices.map((conversation) => (
                <DeviceChannelCard
                  key={conversation.id}
                  conversation={conversation}
                  onDelete={handleDelete}
                />
              ))}
            </div>
          )}

          {/* Desktop table view */}
          {viewMode === "table" && (
            <div className="hidden md:block rounded-xl border border-border/50 bg-card overflow-hidden">
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead title={translateUi("NyxID identifier for this channel — used in the event-gateway URL (POST /api/v1/channel-events/{id})")}>{translateUi("Channel ID")}</TableHead>
                    <TableHead>{translateUi("Channel Name")}</TableHead>
                    <TableHead>{translateUi("Type")}</TableHead>
                    <TableHead>{translateUi("Agent Key")}</TableHead>
                    <TableHead>{translateUi("Status")}</TableHead>
                    <TableHead>{translateUi("Created")}</TableHead>
                    <TableHead className="w-[60px]">{translateUi("Actions")}</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {devices.map((conversation) => (
                    <DeviceChannelRow
                      key={conversation.id}
                      conversation={conversation}
                      onDelete={handleDelete}
                    />
                  ))}
                </TableBody>
              </Table>
            </div>
          )}
        </>
      )}
    </div>
  );
}
