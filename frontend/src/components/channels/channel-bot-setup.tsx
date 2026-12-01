import { MetaCustomerSetup } from "./meta-customer-setup";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useChannelConnectLinkContext } from "@/hooks/use-channel-connect-link";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { useEffect, useRef, useState } from "react";
import { Link, useNavigate } from "@tanstack/react-router";
import { useWatch } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";
import { ArrowRight, Check, ExternalLink } from "lucide-react";
import { toast } from "sonner";
import { useChannelPlatformViews } from "@/hooks/use-channel-platforms";
import { useOrgs } from "@/hooks/use-orgs";
import {
  useCreateChannelBot,
  useTelegramBotProfile,
} from "@/hooks/use-channel-bots";
import {
  buildCreateChannelBotSchema,
  labelIsOptional,
  type CreateChannelBotFormData,
} from "@/schemas/channels";
import { ApiError } from "@/lib/api-client";
import {
  channelBotRegistrationPayload,
  managedConnectPlatform,
} from "@/lib/channel-platforms";
import { CopyableUrlCallout } from "@/components/shared/copyable-url-callout";
import { OrgScopeSelect } from "@/components/shared/org-scope-select";
import { useAppForm } from "@/components/ui/form";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import type {
  ChannelPlatform,
  CreateChannelBotResponse,
} from "@/types/channels";
import { ChannelBotConnect } from "./channel-bot-connect";
import { GuestSetupEditor } from "@/features/channel-guest-access/guest-setup";

/** Shape of a complete BotFather token; partial input is not looked up. */
const TELEGRAM_TOKEN = /^\d{5,}:[\w-]{30,}$/;
const TELEGRAM_LOOKUP_DELAY_MS = 400;

const EMPTY_BOT_CREDENTIALS = {
  bot_token: "",
  app_id: "",
  app_secret: "",
  verification_token: "",
  encrypt_key: "",
  public_key: "",
  phone_number_id: "",
  waba_id: "",
};

export function ChannelBotSetup({
  open,
  onOpenChange,
  defaultOrgId,
  defaultPlatform,
  defaultLabel = "",
  fullPage = false,
  stayInPlace = false,
  prefill,
  onComplete,
  onContinue,
  onFinish,
  continueLabel,
  completionDescription,
  lockOrgScope = false,
  returnTo,
  initialTelegramRequestId,
}: {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  /** Pre-select this org in the scope picker when the page already has one
   *  active. `null` defaults to personal. */
  readonly defaultOrgId: string | null;
  readonly defaultPlatform?: ChannelPlatform;
  readonly defaultLabel?: string;
  readonly fullPage?: boolean;
  /** Keep the reusable dialog in place after connect/setup flows. */
  readonly stayInPlace?: boolean;
  readonly prefill?: Readonly<Record<string, string>>;
  readonly onComplete?: () => void;
  readonly onContinue?: () => void | Promise<void>;
  /** A verified, metadata-only completion back to the source chat. */
  readonly onFinish?: (botId: string) => Promise<void>;
  /** Contextual callers can return to connection setup without claiming an agent binding. */
  readonly continueLabel?: string;
  readonly completionDescription?: string;
  /** Keep contextual organization registration with the selected specialist's owner. */
  readonly lockOrgScope?: boolean;
  readonly returnTo?: string;
  readonly initialTelegramRequestId?: string;
}) {
  useUiTranslation();
  const navigate = useNavigate();
  const link = useChannelConnectLinkContext();
  const catalog = useChannelPlatformViews();
  const { getPlatform } = catalog;
  const actorRevision = useRef(getAssistantIdentityRevision()).current;
  const createBot = useCreateChannelBot(() => {
    if (actorRevision !== getAssistantIdentityRevision()) throw new Error("Your account changed. Reopen setup before continuing.");
  });
  const orgs = useOrgs();
  const [createdBot, setCreatedBot] = useState<CreateChannelBotResponse | null>(
    null,
  );
  const [connectedBotLabel, setConnectedBotLabel] = useState<string>();
  const [connectedBotId, setConnectedBotId] = useState<string | null>(null);
  const [finishing, setFinishing] = useState(false);
  const finishingRef = useRef(false);
  const [completionError, setCompletionError] = useState<string>();
  const completedId = createdBot?.id ?? connectedBotId;
  const dialogContentRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (createdBot && dialogContentRef.current)
      dialogContentRef.current.scrollTop = 0;
  }, [createdBot]);
  const form = useAppForm<CreateChannelBotFormData>({
    mode: "onChange",
    resolver: zodResolver(
      buildCreateChannelBotSchema(catalog.data?.platforms ?? []),
    ),
    defaultValues: {
      ...EMPTY_BOT_CREDENTIALS,
      platform: defaultPlatform ?? "telegram",
      label: defaultLabel,
      target_org_id: defaultOrgId ?? undefined,
    },
  });

  const {
    register,
    handleSubmit,
    setValue,
    control,
    reset,
    getValues,
    formState: { errors, isDirty, isValid },
  } = form;

  const platform = useWatch({ control, name: "platform" });
  const setupNote = getPlatform(platform).setupNote;
  const targetOrgId = useWatch({ control, name: "target_org_id" }) ?? null;
  const showScope =
    !fullPage ||
    Boolean(targetOrgId) ||
    orgs.isError ||
    orgs.data?.some((org) => org.your_role === "admin");
  const label = useWatch({ control, name: "label" });
  const botToken = useWatch({ control, name: "bot_token" }) ?? "";
  const previousPlatform = useRef(defaultPlatform);
  const { mutate: lookupTelegramBot, isPending: lookingUpBot } =
    useTelegramBotProfile();
  const suggestedLabel = useRef<string | null>(null);
  const labelOptional = !link && labelIsOptional(platform);

  // Suggest the bot's Telegram name, but never replace a name the user or
  // link supplied: only a blank field or our own earlier suggestion changes.
  useEffect(() => {
    if (link) return;
    const token = botToken.trim();
    if (platform !== "telegram" || !TELEGRAM_TOKEN.test(token)) return;
    const timer = window.setTimeout(() => {
      lookupTelegramBot(token, {
        onSuccess: (profile) => {
          const current = getValues("label").trim();
          if (
            !profile.label ||
            getValues("bot_token")?.trim() !== token ||
            (current && current !== suggestedLabel.current)
          )
            return;
          suggestedLabel.current = profile.label;
          setValue("label", profile.label, {
            shouldDirty: false,
            shouldTouch: false,
          });
        },
      });
    }, TELEGRAM_LOOKUP_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, [platform, botToken, getValues, lookupTelegramBot, setValue, link]);

  useEffect(() => {
    for (const [name, value] of Object.entries(prefill ?? {})) {
      setValue(name, value, {
        shouldDirty: true,
        shouldTouch: false,
        shouldValidate: true,
      });
    }
  }, [prefill, setValue]);

  // Opening remounts the form with the current page scope. A new deep link
  // can also select a flow while this dialog is already open.
  useEffect(() => {
    const changed = previousPlatform.current !== defaultPlatform;
    previousPlatform.current = defaultPlatform;
    if (
      !changed ||
      !defaultPlatform ||
      defaultPlatform === getValues("platform")
    )
      return;
    reset({
      ...EMPTY_BOT_CREDENTIALS,
      platform: defaultPlatform,
      label: defaultLabel,
      target_org_id: defaultOrgId ?? undefined,
    });
  }, [defaultPlatform, defaultLabel, defaultOrgId, getValues, reset]);

  function changePlatform(next: ChannelPlatform) {
    reset(
      {
        ...EMPTY_BOT_CREDENTIALS,
        platform: next,
        label,
        target_org_id: targetOrgId ?? undefined,
      },
      { keepDefaultValues: true },
    );
    if (!stayInPlace) {
      void navigate({
        to: "/channel-bots",
        search: {
          connect: managedConnectPlatform(next),
          label,
          target_org_id: targetOrgId ?? undefined,
        },
        replace: true,
      });
    }
  }

  function onSubmit(data: CreateChannelBotFormData) {
    if (getPlatform(data.platform).fields.length === 0) return;
    const descriptor = catalog.data?.platforms.find(
      (p) => p.platform === data.platform && p.enabled,
    );
    if (!descriptor) return;
    const payload = channelBotRegistrationPayload(data, descriptor);
    createBot.mutate(payload, {
      onSuccess: (result) => {
        if (result.webhook_secret || fullPage || stayInPlace || result.setup_checks?.some((check) => check.code === "discord_message_content_intent" && check.state === "missing")) {
          setCreatedBot(result);
          if (fullPage) onComplete?.();
          if (!fullPage) reset();
          createBot.reset();
          return;
        }
        toast.success(
          result.credential_source === "telegram_manager"
            ? translateUi("Telegram manager \"{{name}}\" connected", { name: result.platform_bot_username })
            : translateUi("Bot \"{{name}}\" created successfully", { name: result.platform_bot_username }),
        );
        reset();
        createBot.reset();
        if (!fullPage) onOpenChange(false);
        void navigate({
          to: "/channel-bots/$botId",
          params: { botId: result.id },
        });
      },
      onError: (err) => {
        const message =
          err instanceof ApiError ? err.message : "Failed to create bot";
        toast.error(translateErrorMessage(message));
      },
    });
  }

  function changeOpen(next: boolean) {
    onOpenChange(next);
    if (!next) {
      const id = createdBot?.id;
      setCreatedBot(null);
      createBot.reset();
      reset();
      if (id && !stayInPlace)
        void navigate({ to: "/channel-bots/$botId", params: { botId: id } });
    }
  }

  const content = (
    <>
      {!fullPage && (
        <DialogHeader>
          <DialogTitle>
            {completedId
              ? createdBot ? translateUi("{{platform}} Bot Created", { platform: getPlatform(createdBot.platform).label }) : translateUi("{{platform}} Bot Connected", { platform: getPlatform(platform).label })
              : translateUi("Add Channel Bot")}
          </DialogTitle>
          <DialogDescription>
            {completedId
              ? createdBot?.webhook_secret
                ? translateUi("Store this verification secret now. It will not be shown again.")
                : translateUi("Your bot has been added to NyxID.")
              : translateUi("Connect a messaging platform bot to your AI agents.")}
          </DialogDescription>
        </DialogHeader>
      )}

      {catalog.isLoading && (
        <p role="status" className="text-13 text-muted-foreground">{translateUi("Loading platforms...")}</p>
      )}
      {catalog.isError && (
        <p role="alert" className="text-13 text-destructive">{translateUi("Unable to load platforms.")}{" "}
          <button type="button" onClick={() => void catalog.refetch()}>{translateUi("Retry")}</button>
        </p>
      )}
      {completedId ? (
        <div className="space-y-4">
          {["messenger", "instagram"].includes(platform) && completedId && <MetaCustomerSetup botId={completedId} orgId={targetOrgId ?? null} />}
          {(fullPage || stayInPlace) && (
            <div
              role="status"
              className="flex items-start gap-3 rounded-lg border border-success/20 bg-success/5 p-4"
            >
              <Check
                className="mt-0.5 size-4 shrink-0 text-success"
                aria-hidden="true"
              />
              <div className="space-y-1">
                <p className="type-card-title">
                  {createdBot?.label || label || translateUi("Channel bot created")}
                </p>
                {completionDescription && createdBot?.webhook_secret ? <p className="text-13 text-muted-foreground">{translateUi("Save the verification secret below. It will not be shown again.")}</p> : null}
                <p className="text-13 text-muted-foreground">
                  {completionDescription ?? (stayInPlace && connectedBotId
                    ? translateUi("{{value1}} is connected. NyxBot will continue in this chat.", { value1: connectedBotLabel || label || "Your bot" })
                    : createdBot?.webhook_secret
                    ? translateUi("Save the verification secret below. It will not be shown again.")
                    : translateUi("Your bot has been added to NyxID. Open it to review setup and assign an agent."))}
                </p>
              </div>
            </div>
          )}
          {createdBot?.setup_checks?.filter((check) => check.code === "discord_message_content_intent").map((check) => (
            <p key={check.code} role={check.state === "missing" ? "alert" : "status"} className={check.state === "missing" ? "rounded-lg border border-warning/30 bg-warning/5 p-3 text-13 text-warning" : "text-13 text-muted-foreground"}>
              {check.state === "missing"
                ? translateUi("Required: turn on Message Content Intent in Discord Developer Portal > Bot > Privileged Gateway Intents before starting message intake.")
                : check.state === "unknown"
                  ? translateUi("NyxID could not check Message Content Intent. Confirm it is on in Discord Developer Portal > Bot > Privileged Gateway Intents.")
                  : translateUi("Message Content Intent is enabled.")}
            </p>
          ))}
          {createdBot?.webhook_url && (
            <CopyableUrlCallout
              label={createdBot.platform === "discord" ? translateUi("Interactions Endpoint URL") : translateUi("Callback URL")}
              url={createdBot.webhook_url}
              docsHref={getPlatform(createdBot.platform).webhookDocs}
            />
          )}
          {createdBot?.webhook_secret && (
            <CopyableUrlCallout
              label={createdBot.webhook_secret_label ?? translateUi("Webhook Secret")}
              url={createdBot.webhook_secret}
            />
          )}
          {Boolean(createdBot?.setup_instructions?.length) && (
            <ol className="list-decimal space-y-2 pl-4 text-13 text-muted-foreground">
              {createdBot?.setup_instructions?.map((instruction) => (
                <li key={instruction}>{instruction}</li>
              ))}
            </ol>
          )}
          <GuestSetupEditor botId={completedId} />
          <div className="flex justify-end gap-2">
            {completionError && <p role="alert" className="text-13 text-destructive">{completionError}</p>}
            {onContinue && fullPage && !stayInPlace ? <Button variant="outline" asChild><Link to="/channel-bots/$botId" params={{ botId: completedId }}>{translateUi("Open channel bot")}</Link></Button> : null}
            <Button
              variant="primary"
              className={fullPage ? "w-full" : undefined}
              disabled={finishing}
              isLoading={finishing}
              onClick={() => {
                if (onFinish) {
                  if (finishingRef.current) return;
                  finishingRef.current = true;
                  setFinishing(true);
                  setCompletionError(undefined);
                  void onFinish(completedId).then(() => onOpenChange(false)).catch((error: unknown) => {
                    setCompletionError(translateErrorMessage(error instanceof Error ? error.message : "Could not continue the chat. Try again."));
                  }).finally(() => { finishingRef.current = false; setFinishing(false); });
                  return;
                }
                if (onContinue) { void onContinue(); return; }
                if (!fullPage) onOpenChange(false);
                if (!stayInPlace) {
                  void navigate({
                    to: "/channel-bots/$botId",
                    params: { botId: completedId },
                  });
                }
              }}
            >
              {continueLabel ?? (stayInPlace && connectedBotId
                ? translateUi("Back to chat")
                : onContinue ? (returnTo ? translateUi("Back to chat") : translateUi("Continue")) : fullPage || createdBot?.setup_checks?.some((check) => check.code === "discord_message_content_intent" && check.state === "missing") ? translateUi("Open channel bot") : translateUi("Done"))}
              {fullPage && <ArrowRight aria-hidden="true" />}
            </Button>
          </div>
        </div>
      ) : (
        <form onSubmit={handleSubmit(onSubmit)} className="space-y-4">
          <ChannelBotConnect
            platform={platform}
            label={label}
            orgId={targetOrgId}
            expectedOwnerId={lockOrgScope ? defaultOrgId ?? undefined : undefined}
            form={form}
            fullPage={fullPage}
            stayInPlace={stayInPlace}
            returnTo={returnTo}
            initialRequestId={initialTelegramRequestId}
            preferManual={Boolean(prefill && Object.keys(prefill).length)}
            onConnected={(id, replace, result, botLabel) => {
              setConnectedBotLabel(botLabel ?? result?.label);
              if (fullPage || stayInPlace) {
                if (link && result) setCreatedBot(result);
                setConnectedBotId(id);
                if (fullPage) onComplete?.();
                return;
              }
              if (!fullPage) onOpenChange(false);
              void navigate({
                to: "/channel-bots/$botId",
                params: { botId: id },
                replace,
              });
            }}
            renderFields={({ disabled, scopeDescription }) => (
              <>
                {showScope && (
                  <div className="space-y-2">
                    <Label htmlFor="scope">
                      {fullPage ? translateUi("Create for") : translateUi("Scope")}
                    </Label>
                    <OrgScopeSelect
                      id="scope"
                      aria-describedby="scope-description"
                      value={targetOrgId}
                      disabled={disabled || Boolean(link) || lockOrgScope}
                      onChange={(next) =>
                        setValue("target_org_id", next ?? undefined)
                      }
                      label={fullPage ? translateUi("Create for") : translateUi("Scope")}
                    />
                    <p
                      id="scope-description"
                      className="text-13 text-muted-foreground"
                    >
                      {lockOrgScope ? translateUi("This bot must belong to the specialist’s organization to connect to it.") : scopeDescription ??
                        (fullPage
                          ? link ? translateUi("The requesting app selected this account.") : translateUi("Choose your personal account or an organization.")
                          : translateUi("Choose where this bot lives. Org bots are visible to every org admin and can be bound to org-owned agent keys."))}
                    </p>
                  </div>
                )}

                {!fullPage && (
                  <div className="space-y-2">
                    <Label htmlFor="platform">{translateUi("Platform")}</Label>
                    <Select
                      value={platform}
                      onValueChange={(value) =>
                        changePlatform(value as ChannelPlatform)
                      }
                    >
                      <SelectTrigger id="platform">
                        <SelectValue placeholder={translateUi("Select platform")} />
                      </SelectTrigger>
                      <SelectContent>
                        {Object.entries(catalog.platforms)
                          .filter(([, descriptor]) => descriptor.enabled)
                          .map(([id, descriptor]) => (
                            <SelectItem key={id} value={id}>
                              {descriptor.label}
                            </SelectItem>
                          ))}
                      </SelectContent>
                    </Select>
                    {errors.platform && (
                      <p className="text-13 text-destructive">
                        {errors.platform.message}
                      </p>
                    )}
                    {getPlatform(platform).enabled && !stayInPlace && (
                      <Link
                        to="/channel-bots/connect/$platform"
                        params={{ platform }}
                        search={{
                          label: label || undefined,
                          target_org_id: targetOrgId ?? undefined,
                        }}
                        className="inline-flex items-center gap-1.5 type-row-title text-muted-foreground hover:text-foreground"
                      >
                        <ExternalLink className="size-3" aria-hidden="true" />{translateUi("Open full setup page")}</Link>
                    )}
                  </div>
                )}

                <div className="space-y-2">
                  <Label htmlFor="label">
                    {fullPage ? translateUi("Bot name") : translateUi("Label")}
                  </Label>
                  <Input
                    id="label"
                    disabled={disabled || Boolean(link)}
                    placeholder={
                      labelOptional
                        ? translateUi("Your bot's Telegram name")
                        : translateUi("My {{value1}} Bot", { value1: getPlatform(platform).label })
                    }
                    aria-describedby={labelOptional ? "label-hint" : undefined}
                    {...register("label")}
                  />
                  {labelOptional && (
                    <p id="label-hint" className="text-13 text-muted-foreground">
                      {lookingUpBot
                        ? translateUi("Looking up your bot's name...")
                        : translateUi("Optional. Leave blank to use the name from your bot token.")}
                    </p>
                  )}
                  {errors.label && (
                    <p className="text-13 text-destructive">
                      {errors.label.message}
                    </p>
                  )}
                </div>
              </>
            )}
          >
            {platform === "telegram" && !fullPage && (
              <p className="text-13 text-muted-foreground">{translateUi("To connect an existing Telegram manager, enter its bot token here. NyxID keeps its bot creation webhook and adds conversation routing. You can then choose a public default agent or an exact chat route.")}</p>
            )}
            {setupNote && (
              <details
                className="rounded-lg border border-border/70 bg-muted/30 p-3"
                open={!fullPage || platform === "discord"}
              >
                <summary className="cursor-pointer type-row-title">
                  {setupNote.title}
                </summary>
                <ol className="mt-2 list-decimal space-y-2 pl-4 text-13 text-muted-foreground">
                  {setupNote.steps.map((step) => <li key={step}>{step}</li>)}
                </ol>
              </details>
            )}
            {getPlatform(platform).fields.map((field) => (
              <div key={field.name} className="space-y-2">
                <Label htmlFor={field.name}>
                  {field.label}
                  {field.required ? "" : translateUi(" (optional)")}
                </Label>
                <Input
                  id={field.name}
                  type={field.secret ? "password" : "text"}
                  autoComplete={field.secret ? "new-password" : "off"}
                  {...register(field.name)}
                />
                {field.hint && (
                  <p className="text-13 text-muted-foreground">{field.hint}</p>
                )}
                {errors[field.name] && (
                  <p className="text-13 text-destructive">
                    {errors[field.name]?.message}
                  </p>
                )}
              </div>
            ))}

            <div
              className={
                fullPage ? "flex flex-col pt-2" : "flex justify-end gap-2"
              }
            >
              {!fullPage && (
                <Button
                  type="button"
                  variant="outline"
                  disabled={createBot.isPending}
                  onClick={() => onOpenChange(false)}
                >{translateUi("Cancel")}</Button>
              )}
              <Button
                variant="primary"
                type="submit"
                isLoading={createBot.isPending}
                disabled={!catalog.data || !isDirty || !isValid}
              >
                {fullPage
                  ? platform === "telegram"
                    ? translateUi("Connect bot")
                    : translateUi("Create channel bot")
                  : translateUi("Add Bot")}
                {fullPage && <ArrowRight aria-hidden="true" />}
              </Button>
            </div>
          </ChannelBotConnect>
        </form>
      )}
    </>
  );

  if (fullPage)
    return (
      <div ref={dialogContentRef} className="space-y-4">
        {content}
      </div>
    );

  return (
    <Dialog open={open} onOpenChange={changeOpen}>
      <DialogContent
        ref={dialogContentRef}
        // scroll-py-1 keeps keyboard-focused controls fully inside the scrollport when native focus scrolling lands on a fractional edge at larger text sizes (#2218).
        className="channel-connect-dialog max-h-[90dvh] scroll-py-1 overflow-y-auto md:max-w-md"
      >
        {content}
      </DialogContent>
    </Dialog>
  );
}
