import { OwnModels } from "./own-models";
import { NyxBotPricing } from "./nyxbot-pricing";
import { Dialog, DialogBody, DialogContent, DialogHeader, DialogTitle, DialogDescription } from "@/components/ui/dialog";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useState, useSyncExternalStore, type ReactNode } from "react";
import { Check, ChevronDown, ChevronRight } from "lucide-react";
import { toast } from "sonner";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuPortal,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  useChangeNyxAgentModel,
  useNyxAgentModels,
  useNyxBotSettings,
  useUpdateNyxBotSettings,
} from "@/hooks/use-nyxbot-agents";
import {
  ACCESS_MODE_LABEL,
  modelDisplayName,
  modelCannotViewImages,
} from "@/lib/assistant/nyxbot-labels";
import type { NyxAgentAccessMode } from "@/schemas/assistant-nyxagent";
import { modelOptions } from "./nyxbot-access-controls";
import { reasoningOptions } from "./reasoning-options";

const MODES: readonly NyxAgentAccessMode[] = [
  "autopilot",
  "nyxmode",
  "ask_every_time",
];

/** One footer menu for the thread's model and effective action permissions. */
export function ComposerSettings({
  conversationId,
  agentId,
  model,
  reasoningEffort,
  onDraftEffortChange,
  onDraftModelChange,
  ownPicker,
  agentOverride,
  active = false,
  disabled = false,
  onVoiceSettings,
}: {
  readonly conversationId?: string;
  readonly agentId?: string;
  readonly model: string;
  readonly reasoningEffort?: string | null;
  readonly onDraftEffortChange?: (value: string | null) => void;
  readonly onDraftModelChange: (model: string) => void;
  readonly ownPicker?: readonly [boolean, (open: boolean) => void];
  readonly agentOverride?: NyxAgentAccessMode | null;
  readonly active?: boolean;
  readonly disabled?: boolean;
  readonly onVoiceSettings?: () => void;
}) {
  useUiTranslation();
  const [pricingOpen, setPricingOpen] = useState(false);
  const modelPolicy = useFeature(FEATURE_FLAG.ASSISTANT_MODEL_POLICY);
  const modelControls = useFeature(FEATURE_FLAG.ASSISTANT_MODEL_CONTROLS);
  const ownKeys = useFeature(FEATURE_FLAG.OWN_MODEL_KEYS);
  const localPicker = useState(false);
  const [ownOpen, setOwnOpen] = ownPicker ?? localPicker;
  const advancedControls = modelPolicy || modelControls || ownKeys;
  const thinking = model === (modelPolicy ? "auto-thinking" : "nyxagent/research");
  const nextThinkingModel = modelPolicy ? (thinking ? "auto" : "auto-thinking") : (thinking ? "nyxagent/chat" : "nyxagent/research");
  const menuLabel = advancedControls
    ? "Model and permissions"
    : "Thinking and permissions";
  const models = useNyxAgentModels(true, { conversationId, agentId });
  const settings = useNyxBotSettings();
  const changeModel = useChangeNyxAgentModel();
  const changePermissions = useUpdateNyxBotSettings();
  const personal = models.ownProviders && model.startsWith("nyxid/own-");
  const slug = model.split(".").at(-1);
  const provider = models.ownProviders?.find(p => p.slug === slug)?.name ?? (slug === "custom" ? translateUi("Custom endpoint") : slug);
  const pickerModel = modelPolicy && thinking ? "auto" : model;
  const options = modelOptions(models.data, pickerModel);
  const selected = options.find((row) => row.id === model);
  const reasoning = reasoningOptions(selected, reasoningEffort);
  const name = model.startsWith("nyxid/own-") && !models.data?.some(m=>m.id===model) ? translateUi("Check your model key") : model ? modelDisplayName(selected ?? { id: model, label: model }) : "Model unavailable";
  const mode = agentOverride ?? settings.data?.access_mode;
  const accessLabel = mode ? ACCESS_MODE_LABEL[mode] : "Permissions";
  const triggerLabel = advancedControls
    ? name
    : `${accessLabel}${thinking ? ", Thinking" : ""}`;
  const modelLocked =
    active || changeModel.isPending || models.isPending || models.isError;
  const permissionsLocked =
    active || Boolean(agentOverride) || changePermissions.isPending || !settings.data;

  function selectModel(next: string, effort?: string | null) {
    if (next === model && (effort === undefined || effort === reasoningEffort)) return;
    if (!conversationId) {
      if (effort === undefined) onDraftModelChange(next);
      else onDraftEffortChange?.(effort);
      return;
    }
    void changeModel
      .mutateAsync({ conversationId, model: next, reasoningEffort: effort })
      .catch((error: unknown) => {
        toast.error(
          translateErrorMessage(error instanceof Error
            ? error.message
            : "Could not change the model."),
        );
      });
  }

  return (
    <>
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          data-composer-settings-trigger=""
          disabled={disabled}
          aria-label={translateUi("{{menuLabel}}: {{triggerLabel}}{{value}}", { menuLabel: menuLabel, triggerLabel: triggerLabel, value: advancedControls && mode ? `, ${accessLabel}` : "" })}
          // On Home's tall composer the trigger is an outlined pill.
          className="flex h-8 min-w-0 max-w-full items-center gap-1.5 rounded-lg px-2 text-14 text-muted-foreground transition-colors hover:bg-overlay hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50 [[data-composer-inline]_&]:h-10 [[data-composer-inline]_&]:rounded-full [[data-composer-inline]_&]:border [[data-composer-inline]_&]:border-line-strong [[data-composer-inline]_&]:px-4 [[data-composer-inline]_&]:text-15"
        >
          <span className="flex min-w-0 items-center text-foreground">
            <span className="truncate">
              {advancedControls ? name : accessLabel}
            </span>
            {!advancedControls && thinking && (
              <span className="shrink-0">{translateUi(", Thinking")}</span>
            )}
          </span>
          <ChevronDown aria-hidden className="h-3 w-3 shrink-0 [[data-composer-inline]_&]:hidden" />
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent
        side="top"
        align="end"
        sideOffset={6}
        collisionPadding={12}
        aria-label={menuLabel}
        className="w-56 max-w-[calc(100vw-2rem)] max-h-[var(--radix-dropdown-menu-content-available-height)] overflow-y-auto p-1"
      >
        {(!advancedControls || (modelPolicy && (model === "auto" || thinking))) && (
          <DropdownMenuItem
            role="menuitemcheckbox"
            aria-label={translateUi("Thinking mode")}
            aria-checked={thinking}
            disabled={
              modelLocked ||
              (!modelPolicy && !options.some(
                (row) => row.id === nextThinkingModel && row.available,
              ))
            }
            className="min-h-8 px-2"
            onSelect={(event) => {
              event.preventDefault();
              selectModel(nextThinkingModel);
            }}
          >
            <span className="flex-1">{translateUi("Thinking")}</span>
            <span
              aria-hidden
              className={`flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors ${thinking ? "bg-primary" : "bg-muted-foreground/30"}`}
            >
              <span
                className={`h-3 w-3 rounded-full bg-white transition-transform ${thinking ? "translate-x-3" : "translate-x-0"}`}
              />
            </span>
          </DropdownMenuItem>
        )}
        {!advancedControls && models.isError && (
          <DropdownMenuItem onSelect={() => void models.refetch()}>{translateUi("Retry loading settings")}</DropdownMenuItem>
        )}
        {!advancedControls && <DropdownMenuSeparator className="my-0.5" />}
        {advancedControls && (
          <>
            {reasoning && <>
              {reasoning.readOnly ? (
                <DropdownMenuItem disabled className="min-h-8 px-2">
                  <span className="flex-1">{translateUi("Reasoning")}</span>
                  <span className="min-w-0 truncate text-muted-foreground">{reasoning.summary}</span>
                </DropdownMenuItem>
              ) : (
                <SettingsSection label={translateUi("Reasoning")} value={reasoning.summary}>
                  {reasoning.options.map(({ value, label }) => (
                    <DropdownMenuItem key={value ?? ""} role="menuitemradio"
                      aria-checked={reasoning.choice === value} disabled={modelLocked}
                      onSelect={() => selectModel(model, value)} className="min-h-8 px-2">
                      <span className="min-w-0 flex-1 break-words">{label}</span>
                      {reasoning.choice === value && <Check aria-hidden className="shrink-0" />}
                    </DropdownMenuItem>
                  ))}
                </SettingsSection>
              )}
              <DropdownMenuSeparator className="my-0.5" />
            </>}
            <SettingsSection label={translateUi("Model")} value={name}>
              {options.map((row) => (
                <DropdownMenuItem
                  key={row.id}
                  role="menuitemradio"
                  aria-checked={pickerModel === row.id}
                  disabled={modelLocked || !row.available}
                  onSelect={() => selectModel(row.id)}
                  className="min-h-8 px-2"
                >
                  <span className="min-w-0 flex-1 break-words">
                    {modelDisplayName(row)}
                    {modelCannotViewImages(row) && <span className="ml-2 text-13 text-muted-foreground">{translateUi("Can’t view images")}</span>}
                    {row.id.startsWith("nyxid/") && row.description && <span className="block text-13 text-muted-foreground">{row.description}</span>}
                    {!row.available && !models.isPending
                      ? translateUi(" (unavailable)")
                      : ""}
                  </span>
                  {pickerModel === row.id && (
                    <Check aria-hidden className="shrink-0" />
                  )}
                </DropdownMenuItem>
              ))}
              {models.ownProviders && <DropdownMenuItem disabled={modelLocked} onSelect={() => setOwnOpen(true)}>{translateUi("Use your own key")}</DropdownMenuItem>}
              {models.isError && (
                <DropdownMenuItem onSelect={() => void models.refetch()}>{translateUi("Retry loading models")}</DropdownMenuItem>
              )}
            </SettingsSection>
            <DropdownMenuSeparator className="my-0.5" />
          </>
        )}
        <SettingsSection
          label={translateUi("Permissions")}
          value={mode ? ACCESS_MODE_LABEL[mode] : "Loading…"}
        >
          {MODES.map((value) => (
            <DropdownMenuItem
              key={value}
              role="menuitemradio"
              aria-checked={mode === value}
              disabled={permissionsLocked}
              className="min-h-8 px-2"
              onSelect={() => {
                if (value === mode) return;
                void changePermissions
                  .mutateAsync({ access_mode: value })
                  .catch((error: unknown) => {
                    toast.error(
                      translateErrorMessage(error instanceof Error
                        ? error.message
                        : "Could not change permissions."),
                    );
                  });
              }}
            >
              <span className="flex-1">{translateUi(ACCESS_MODE_LABEL[value])}</span>
              {mode === value && <Check aria-hidden />}
            </DropdownMenuItem>
          ))}
          {settings.isError && (
            <DropdownMenuItem onSelect={() => void settings.refetch()}>{translateUi("Retry loading permissions")}</DropdownMenuItem>
          )}
        </SettingsSection>
        <DropdownMenuSeparator className="my-0.5" />
        <DropdownMenuItem onSelect={() => setPricingOpen(true)}>{translateUi("NyxBot pricing")}</DropdownMenuItem>
        {onVoiceSettings && <>
          <DropdownMenuSeparator className="my-0.5" />
          <DropdownMenuItem onSelect={onVoiceSettings}>{translateUi("Voice settings")}</DropdownMenuItem>
        </>}
      </DropdownMenuContent>
    </DropdownMenu>
    {personal && <button type="button" disabled={modelLocked} onClick={() => setOwnOpen(true)}
      className="max-w-44 truncate text-left type-secondary text-violet-deep">
      {models.data?.some(m => m.id === model)
        ? translateUi("Check {{provider}} key", { provider })
        : translateUi("{{provider}} needs attention. Check your key or choose another model.", {provider})}
    </button>}
    {models.ownProviders && <OwnModels providers={models.ownProviders} open={ownOpen} onClose={() => setOwnOpen(false)} onPick={selectModel} />}
    <Dialog open={pricingOpen} onOpenChange={setPricingOpen}>
      <DialogContent scrollMode="body">
        <DialogHeader><DialogTitle>{translateUi("NyxBot pricing")}</DialogTitle><DialogDescription>{translateUi("Retail prices")}</DialogDescription></DialogHeader>
        <DialogBody>{pricingOpen && <NyxBotPricing modelId={model} expanded />}</DialogBody>
      </DialogContent>
    </Dialog>
    </>
  );
}

const NARROW_MENU_QUERY = "(max-width: 639px)";

function subscribeToMenuWidth(onChange: () => void) {
  const query = window.matchMedia(NARROW_MENU_QUERY);
  query.addEventListener("change", onChange);
  return () => query.removeEventListener("change", onChange);
}

/** Expand within the menu on phones, where adjacent flyouts cannot fit. */
function SettingsSection({
  label,
  value,
  children,
}: {
  readonly label: string;
  readonly value: string;
  readonly children: ReactNode;
}) {
  useUiTranslation();
  const narrow = useSyncExternalStore(
    subscribeToMenuWidth,
    () => window.matchMedia(NARROW_MENU_QUERY).matches,
    () => false,
  );
  const [expanded, setExpanded] = useState(false);
  const summary = (
    <>
      <span className="shrink-0">{label}</span>
      <span className="min-w-0 flex-1 truncate text-right text-muted-foreground">
        {value}
      </span>
      <ChevronRight
        aria-hidden
        className={`h-3.5 w-3.5 shrink-0 text-muted-foreground ${narrow && expanded ? "rotate-90" : ""}`}
      />
    </>
  );
  const triggerClass =
    "min-h-8 gap-2 rounded-md px-2 text-14 focus:bg-overlay-strong data-[state=open]:bg-overlay-strong";

  if (narrow) {
    return (
      <>
        <DropdownMenuItem
          className={triggerClass}
          aria-expanded={expanded}
          onSelect={(event) => {
            event.preventDefault();
            setExpanded(!expanded);
          }}
        >
          {summary}
        </DropdownMenuItem>
        {expanded && (
          <div
            role="group"
            aria-label={label}
            className="ml-2 border-l border-border pl-1"
          >
            {children}
          </div>
        )}
      </>
    );
  }

  return (
    <DropdownMenuSub>
      <DropdownMenuSubTrigger className={triggerClass}>
        {summary}
      </DropdownMenuSubTrigger>
      <DropdownMenuPortal>
        <DropdownMenuSubContent
          sideOffset={6}
          collisionPadding={12}
          className="w-56 max-w-[calc(100vw-1.5rem)] max-h-[var(--radix-dropdown-menu-content-available-height)] overflow-y-auto bg-popover p-1"
        >
          {children}
        </DropdownMenuSubContent>
      </DropdownMenuPortal>
    </DropdownMenuSub>
  );
}
