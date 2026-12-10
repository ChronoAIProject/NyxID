import { useUiTranslation, translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useEffect, useMemo } from "react";
import { useAppForm } from "@/components/ui/form";
import { zodResolver } from "@hookform/resolvers/zod";
import { useCreateDeviceConversation } from "@/hooks/use-channel-conversations";
import { useApiKeys } from "@/hooks/use-api-keys";
import { createDeviceConversationSchema, type CreateDeviceConversationFormData } from "@/schemas/channels";
import { ApiError } from "@/lib/api-client";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { toast } from "sonner";

export function CreateDeviceChannelDialog({
  open,
  onOpenChange,
  defaultOrgId,
}: {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly defaultOrgId: string | null;
}) {
  useUiTranslation();
  const createDevice = useCreateDeviceConversation();
  const { data: apiKeys } = useApiKeys({ orgId: defaultOrgId });

  // Device events arrive through an agent callback URL, so only keys with
  // one configured are selectable.
  const activeApiKeys = useMemo(
    () => (apiKeys ?? []).filter((k) => k.is_active && k.platform !== "nyxid-assistant"),
    [apiKeys],
  );

  const {
    register,
    handleSubmit,
    setValue,
    watch,
    reset,
    formState: { errors },
  } = useAppForm<CreateDeviceConversationFormData>({
    resolver: zodResolver(createDeviceConversationSchema),
    defaultValues: {
      platform_conversation_id: "",
      agent_api_key_id: "",
      target_org_id: defaultOrgId ?? undefined,
    },
  });

  useEffect(() => {
    if (!open) return;
    reset({
      platform_conversation_id: "",
      agent_api_key_id: "",
      target_org_id: defaultOrgId ?? undefined,
    });
  }, [open, defaultOrgId, reset]);

  function onSubmit(data: CreateDeviceConversationFormData) {
    // react-hook-form's `register` submits `""` for blank text inputs.
    // Drop empty strings so the backend's default ("device") applies
    // instead of being overwritten with an empty conversation type.
    const conversationType =
      data.platform_conversation_type && data.platform_conversation_type.trim().length > 0
        ? data.platform_conversation_type.trim()
        : undefined;

    createDevice.mutate(
      {
        platform_conversation_id: data.platform_conversation_id,
        agent_api_key_id: data.agent_api_key_id,
        platform_conversation_type: conversationType,
        target_org_id:
          data.target_org_id && data.target_org_id.length > 0
            ? data.target_org_id
            : undefined,
      },
      {
        onSuccess: (created) => {
          // Surface the NyxID row _id — this is the path parameter for
          // POST /api/v1/channel-events/{conversation_id}, NOT the
          // logical `platform_conversation_id` the user typed in.
          toast.success(
            translateUi("Device channel created (ID: {{value1}}). Copy this ID — it's the path parameter for /channel-events.", { value1: created.id }),
          );
          reset();
          onOpenChange(false);
        },
        onError: (err) => {
          toast.error(
            translateErrorMessage(err instanceof ApiError
              ? err.message
              : "Failed to create device channel"),
          );
        },
      },
    );
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="md:max-w-md">
        <DialogHeader>
          <DialogTitle>{translateUi("Add Device Channel")}</DialogTitle>
          <DialogDescription>{translateUi("Device channels receive events through")}{" "}
            <code className="text-14">
              POST /api/v1/channel-events/&#123;conversation_id&#125;
            </code>
            {translateUi(". No bot token is required — authenticate with the agent API key configured below. ")}</DialogDescription>
        </DialogHeader>

        <form onSubmit={handleSubmit(onSubmit)} className="space-y-4">
          <div className="space-y-2">
            <Label htmlFor="platform_conversation_id">{translateUi("Device Channel ID")}</Label>
            <Input
              id="platform_conversation_id"
              placeholder="household-camera"
              {...register("platform_conversation_id")}
            />
            <p className="text-13 text-muted-foreground">{translateUi("The logical name the device will POST to. Must be unique per owner.")}</p>
            {errors.platform_conversation_id && (
              <p className="text-13 text-destructive">
                {errors.platform_conversation_id.message}
              </p>
            )}
          </div>

          <div className="space-y-2">
            <Label>{translateUi("Agent API Key")}</Label>
            {activeApiKeys.length === 0 ? (
              <p className="text-13 text-muted-foreground">{translateUi("No active agent API keys in this scope. Create one with a callback URL first.")}</p>
            ) : (
              <Select
                value={watch("agent_api_key_id") ?? ""}
                onValueChange={(value) => setValue("agent_api_key_id", value)}
              >
                <SelectTrigger>
                  <SelectValue placeholder={translateUi("Select an API key")} />
                </SelectTrigger>
                <SelectContent>
                  {activeApiKeys.map((key) => (
                    <SelectItem
                      key={key.id}
                      value={key.id}
                      disabled={!key.callback_url}
                    >
                      {key.name}
                      {!key.callback_url ? translateUi(" -- no callback URL") : ""}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            )}
            {errors.agent_api_key_id && (
              <p className="text-13 text-destructive">
                {errors.agent_api_key_id.message}
              </p>
            )}
          </div>

          <div className="space-y-2">
            <Label htmlFor="platform_conversation_type">{translateUi("Channel Type (optional)")}</Label>
            <Input
              id="platform_conversation_type"
              placeholder={translateUi("device")}
              {...register("platform_conversation_type")}
            />
            <p className="text-13 text-muted-foreground">{translateUi("Freeform label surfaced to the agent as")}<code className="mx-1 text-14">conversation.conversation_type</code>
              (e.g. <code className="text-14">camera</code>,{" "}
              <code className="text-14">sensor</code>{translateUi("). Defaults to")}<code className="mx-1 text-14">device</code>.
            </p>
            {errors.platform_conversation_type && (
              <p className="text-13 text-destructive">
                {errors.platform_conversation_type.message}
              </p>
            )}
          </div>

          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              onClick={() => onOpenChange(false)}
            >{translateUi("Cancel")}</Button>
            <Button variant="primary" type="submit" disabled={createDevice.isPending}>
              {createDevice.isPending ? translateUi("Creating...") : translateUi("Create Device Channel")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
