import { VoiceRippleBanner } from "./avatar/voice-ripple-banner";
import { AgentAvatar, type AvatarAgent } from "./nyxbot-agent-avatar";
import { resolveAvatar,resolveProcess } from "@/lib/assistant/agent-avatar-model";
import { useAgentAvatarsEnabled } from "@/hooks/use-agent-avatars";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useEffectEvent, useRef, useState } from "react";
import {
  Mic,
  MicOff,
  PhoneOff,
  Square,
  Volume2,
  VolumeX,
  Minimize2,
  Maximize2,
  Settings2,
} from "lucide-react";
import type { PreparedMicrophone } from "@/lib/microphone-capture";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { Button } from "@/components/ui/button";
import { useAppForm } from "@/components/ui/form";
import { metricLabel, PRICE_FRACTIONAL_DIGITS } from "@/schemas/billing-metrics";
import { api } from "@/lib/api-client";
import { formatCreditAmount } from "@/lib/credits";
import { useAuthStore } from "@/stores/auth-store";
import { nyxBotApi } from "@/lib/assistant/nyxbot-api";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import type { VoiceView } from "./voice-captions";
import { useAssistantVoice } from "@/hooks/use-assistant-voice";
import {
  voiceOptionsSchema,
  type VoiceOption,
  type VoicePreferences,
} from "@/schemas/assistant-voice";

function tariff(option: VoiceOption) {
  if (option.key_source === "own" && !option.pricing) {
    const tokens = option.reported_token_pricing;
    const prices = tokens
      ? [tokens, ...tokens.components].filter(
          (p) => p.sync_status === "synced" && p.metric.includes("tokens"),
        )
      : [];
    return {
      prices,
      reported: true,
      notice: prices.length
        ? translateUi("No NyxID duration charge; your provider's charges still apply")
        : translateUi("No NyxID voice charge; your provider's charges still apply"),
    };
  }
  const prices = option.pricing
    ? [option.pricing, ...option.pricing.components]
    : [];
  const duration = prices.find(
    (p) => p.metric === "voice_seconds" && p.sync_status === "synced",
  );
  const extras = prices.filter(
    (p) =>
      p.sync_status === "synced" &&
      p.metric !== "voice_seconds" &&
      (p.metric === "requests" ||
        (option.voice.protocol === "xai_realtime" &&
          p.metric.includes("tokens")) ||
        option.voice.billing_metrics.includes(
          p.metric as (typeof option.voice.billing_metrics)[number],
        )),
  );
  return duration
    ? { prices: [duration, ...extras] }
    : { prices: [], notice: translateUi("Voice tariff unavailable") };
}

function voiceRateText(
  price: { metric: string; credits_per_unit: string },
  reported?: boolean,
): string {
  const amount = formatCreditAmount(price.credits_per_unit, PRICE_FRACTIONAL_DIGITS);
  if (price.metric === "voice_seconds")
    return translateUi("Call duration: {{amount}} per second", { amount });
  if (price.metric === "requests")
    return translateUi("Call start: {{amount}} per start", { amount });
  const metric = metricLabel(price.metric, 1);
  return reported
    ? translateUi("{{metric}}: {{amount}} per reported token", { amount, metric })
    : translateUi("{{metric}}: {{amount}} per token", { amount, metric });
}

function VoiceCreditUsage({ option }: { option: VoiceOption }) {
  useUiTranslation();
  const { prices, notice, reported } = tariff(option);
  return (
    <details className="mt-3 text-14 text-text-tertiary">
      <summary className="cursor-pointer">{translateUi("Credit usage")}</summary>
      <div className="mt-2 space-y-1">
        {notice && <p>{notice}</p>}
        {prices.length > 0 && (
          <ul role="list">
            {prices.map((price) => (
              <li key={price.metric}>{voiceRateText(price, reported)}</li>
            ))}
          </ul>
        )}
        <p>
          {option.billing_owner === "organization"
            ? translateUi("Paid by the organization.")
            : translateUi("Paid by you.")}
        </p>
      </div>
      <p className="mt-1">{translateUi("Assistant tasks are billed separately. Muting keeps the call running and billed.")}{" "}
        {option.billing_owner === "organization"
          ? translateUi("Charges are recorded against the organization's credits.")
          : translateUi("View recorded charges in your account menu under Usage.")}
      </p>
    </details>
  );
}

/** Media remains mounted when minimized; starting always needs a gesture. */
export function VoicePanel({
  threadId,
  agent,
  panelId,
  savedPreferences,
  preparation,
  settingsRequest = 0,
  preferencesReady = true,
  settingsOnly = false,
  preferencesError = false,
  onRetryPreferences,
  onClose,
  onViewChange,
}: {
  threadId: string;
  agent?:AvatarAgent;
  panelId?: string;
  savedPreferences?: VoicePreferences | null;
  preparation?: PreparedMicrophone;
  settingsRequest?: number;
  preferencesReady?: boolean;
  settingsOnly?: boolean;
  preferencesError?: boolean;
  onRetryPreferences?: () => Promise<unknown>;
  onClose: () => void;
  onViewChange?: (view: VoiceView) => void;
}) {
  useUiTranslation();
  const voice = useAssistantVoice(threadId);
  const avatarsEnabled=useAgentAvatarsEnabled();
  const process=resolveProcess({surface:'voice',voice:{inputAccepting:voice.connected&&!voice.starting&&!!voice.inputAccepting,outputPlaying:voice.connected&&!voice.speakerMuted&&voice.activity.output>0,outputLevel:voice.activity.output},connection:voice.connectionStatus?{status:voice.connectionStatus==='ready'?'ready':voice.connectionStatus==='reconnecting'?'reconnecting':'connecting',restoredInSession:!!voice.restoredEvent}:undefined});
  const avatarMood=process.state==='idle'&&process.connection?process.connection:process.state;

  const actorId = useAuthStore((state) => state.user?.id);
  const queryClient = useQueryClient();
  const [saving, setSaving] = useState(false);
  const [callPreferences, setCallPreferences] = useState<VoicePreferences>();
  const active = voice.starting || voice.connected;
  const effectivePreferences = active
    ? (callPreferences ?? savedPreferences)
    : savedPreferences;
  const preparingCapture = Boolean(preparation && !preparation.isClosed);
  useEffect(() => {
    onViewChange?.({
      panelId,
      threadId,
      actorId,
      snapshot: voice.snapshot,
      active: voice.starting || voice.connected || preparingCapture,
      activity: voice.activity,
    });
  }, [
    onViewChange,
    panelId,
    threadId,
    actorId,
    voice.snapshot,
    voice.starting,
    voice.connected,
    voice.activity,
    preparingCapture,
  ]);
  const [settingsOpen, setSettingsOpen] = useState(Boolean(settingsRequest));
  const [seenSettingsRequest, setSeenSettingsRequest] =
    useState(settingsRequest);
  if (seenSettingsRequest !== settingsRequest) {
    setSeenSettingsRequest(settingsRequest);
    if (settingsRequest) setSettingsOpen(true);
  }
  const [minimized, setMinimized] = useState(false);
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  const [settingsError, setSettingsError] = useState<string | null>(null);
  const [retrying, setRetrying] = useState(false);
  const [selected, setSelected] = useState("");
  const preferencesForm = useAppForm<
    Pick<VoicePreferences, "input_mode" | "voice" | "notify_on_completion">
  >({
    defaultValues: {
      input_mode: savedPreferences?.input_mode ?? "automatic",
      voice: savedPreferences?.voice ?? null,
      notify_on_completion: savedPreferences?.notify_on_completion ?? false,
    },
  });
  const hydrated = useRef(preferencesReady && !preferencesError);
  const hydratePreferences = useEffectEvent(() => {
    if (hydrated.current || !preferencesReady || preferencesError) return;
    hydrated.current = true;
    preferencesForm.reset({
      input_mode: savedPreferences?.input_mode ?? "automatic",
      voice: savedPreferences?.voice ?? null,
      notify_on_completion: savedPreferences?.notify_on_completion ?? false,
    });
  });
  useEffect(() => {
    hydratePreferences();
  }, [preferencesReady, preferencesError]);
  const configuredInputMode = preferencesForm.watch("input_mode");
  const preferredVoice = preferencesForm.watch("voice");
  const notifyOnCompletion = preferencesForm.watch("notify_on_completion");
  const { reset } = preferencesForm;
  const { isDirty } = preferencesForm.formState;
  useEffect(() => {
    if (!active && !isDirty && preferencesReady && !preferencesError)
      reset({
        input_mode: savedPreferences?.input_mode ?? "automatic",
        voice: savedPreferences?.voice ?? null,
        notify_on_completion: savedPreferences?.notify_on_completion ?? false,
      });
  }, [
    active,
    isDirty,
    preferencesReady,
    preferencesError,
    savedPreferences,
    reset,
  ]);
  const options = useQuery({
    queryKey: ["assistant-voice-options", actorId, threadId],
    retry: false,
    queryFn: async () =>
      voiceOptionsSchema.parse(
        await api.get(
          `/assistant/nyxagent/voice/options${threadId ? `?conversation_id=${encodeURIComponent(threadId)}` : ""}`,
        ),
      ),
  });
  const choices = options.data?.options ?? [];
  // An explicit or saved paid source is exact. Unavailable preferences never
  // authorize silently starting another service/connection/model.
  const option =
    !active && selected
      ? choices.find(
          (o) =>
            `${o.service_id}:${o.connection_id ?? o.key_source}:${o.model}` ===
            selected,
        )
      : effectivePreferences
        ? choices.find(
            (o) =>
              o.service_id === effectivePreferences.service_id &&
              o.connection_id === effectivePreferences.connection_id &&
              o.key_source === effectivePreferences.key_source &&
              o.model === effectivePreferences.model,
          )
        : (choices.find(
            (o) =>
              o.available && o.default_model && o.key_source === "platform",
          ) ??
          choices.find((o) => o.available && o.default_model) ??
          choices.find((o) => o.available));
  const isGrok = option?.voice.protocol === "xai_realtime";
  const startNewCall = !isGrok && voice.hasConnected;
  const inputMode =
    active && callPreferences
      ? callPreferences.input_mode
      : isGrok
        ? "push_to_talk"
        : configuredInputMode;
  const voiceName =
    option?.voice.voices.find(
      (v) =>
        v.id ===
        (active && callPreferences ? callPreferences.voice : preferredVoice),
    )?.id ??
    option?.voice.voices[0]?.id ??
    null;
  const settingsDisabled =
    active || !preferencesReady || preferencesError || retrying || saving;
  const elapsed = voice.snapshot
    ? Math.max(
        0,
        Math.floor(
          ((voice.snapshot.session.closed_at
            ? Date.parse(voice.snapshot.session.closed_at)
            : now) -
            Date.parse(voice.snapshot.session.created_at)) /
            1000,
        ),
      )
    : 0;
  const timer = `${Math.floor(elapsed / 60)}:${String(elapsed % 60).padStart(2, "0")}`;
  const status = voice.starting
    ? voice.connectionStatus === "microphone"
      ? "Opening microphone"
      : voice.connectionStatus === "audio"
        ? "Preparing audio"
        : voice.connectionStatus === "reconnecting"
          ? translateUi("Reconnecting")
          : "Connecting"
    : voice.snapshot?.session.state === "active"
      ? "Connected"
      : voice.snapshot?.session.state === "closing"
        ? "Ending"
        : "Ready";
  const initialConnection = voice.starting && voice.connectionStatus !== "reconnecting";
  const microphoneMuted = voice.snapshot?.session.muted ?? false;
  const canTalk =
    voice.connected &&
    !voice.starting &&
    !microphoneMuted &&
    voice.snapshot?.session.state === "active" &&
    !voice.snapshot.session.input_muted;
  const selectionKey = option
    ? `${option.service_id}:${option.connection_id ?? option.key_source}:${option.model}`
    : "";
  function selectedPreferences(): VoicePreferences | undefined {
    if (!option?.available) return;
    return {
      service_id: option.service_id,
      connection_id: option.connection_id,
      key_source: option.key_source,
      model: option.model,
      voice: voiceName,
      input_mode: inputMode,
      language: savedPreferences?.language ?? null,
      notify_on_completion: notifyOnCompletion,
    };
  }
  async function remember(preferences: VoicePreferences) {
    const startingActor = actorId;
    if (!startingActor || useAuthStore.getState().user?.id !== startingActor)
      throw new Error("Your account changed. Start voice again.");
    // The session request carries these preferences and revalidates access
    // and funding. An unchanged saved selection needs no settings round trip.
    if (
      savedPreferences &&
      (Object.keys(preferences) as (keyof VoicePreferences)[]).every(
        (key) => preferences[key] === savedPreferences[key],
      )
    )
      return;
    try {
      const settings = await nyxBotApi.updateSettings({
        voice: preferences,
      });
      if (useAuthStore.getState().user?.id !== startingActor)
        throw new Error("Your account changed. Start voice again.");
      // Only the server-confirmed response replaces the original actor's
      // cache. A later panel remount must see the preferences just saved.
      queryClient.setQueryData(
        nyxBotQueryKeys.settings(startingActor),
        settings,
      );
    } catch {
      if (useAuthStore.getState().user?.id === startingActor)
        setSettingsError(
          "Voice preferences could not be saved. Please try again.",
        );
      throw new Error("Voice preferences could not be saved.");
    }
  }
  async function saveSettings() {
    const preferences = selectedPreferences();
    if (!preferences || settingsDisabled || options.isError) return;
    setSettingsError(null);
    setSaving(true);
    try {
      await remember(preferences);
      if (settingsOnly) onClose();
    } catch {
      /* remember reports the account-scoped error. */
    } finally {
      setSaving(false);
    }
  }
  async function start(prepared?: PreparedMicrophone) {
    const preferences = selectedPreferences();
    if (!preferences || settingsOnly || settingsDisabled || options.isError)
      return;
    setSettingsError(null);
    setCallPreferences(preferences);
    await voice.start(
      preferences,
      isGrok ? "xai_realtime" : undefined,
      () => remember(preferences),
      ...(prepared ? ([prepared] as const) : []),
    );
  }

  async function retryLoading() {
    setRetrying(true);
    setSettingsError(null);
    try {
      await Promise.all([
        ...(options.isError ? [options.refetch()] : []),
        ...(preferencesError && onRetryPreferences
          ? [onRetryPreferences()]
          : []),
      ]);
    } catch {
      setSettingsError(
        "Voice settings could not be loaded. Check your connection and try again.",
      );
    } finally {
      setRetrying(false);
    }
  }
  const loadingError = preferencesError || options.isError;
  const retryControl = !active && loadingError && (
    <Button
      size="sm"
      variant="ghost"
      disabled={retrying || options.isFetching || !preferencesReady}
      onClick={() => void retryLoading()}
    >
      {retrying ? translateUi("Retrying…") : translateUi("Retry voice loading")}
    </Button>
  );

  const attempted = useRef<PreparedMicrophone | undefined>(undefined);
  const automaticStart = useEffectEvent((prepared: PreparedMicrophone) =>
    start(prepared),
  );
  useEffect(() => {
    if (
      settingsOnly ||
      retrying ||
      !preferencesReady ||
      !preparation ||
      attempted.current === preparation ||
      active ||
      (!options.data && !options.isError)
    )
      return;
    // Defer so effect rehearsal can cancel before starting a call.
    const timer = setTimeout(() => {
      attempted.current = preparation;
      if (preparation.isClosed) return;
      if (
        preferencesError ||
        options.isError ||
        !option?.available ||
        (savedPreferences?.voice &&
          !option.voice.voices.some(
            (item) => item.id === savedPreferences.voice,
          )) ||
        (option.voice.protocol === "xai_realtime" &&
          savedPreferences?.input_mode === "automatic")
      ) {
        preparation.close();
        setSettingsError(
          preferencesError
            ? "Voice preferences could not be loaded. Check your connection and try again."
            : options.isError
              ? "Voice options could not be loaded. Check your connection and try again."
              : "Your selected voice source is unavailable. Choose a source in Voice settings, then use the waveform to try again.",
        );
        return;
      }
      void automaticStart(preparation);
    }, 0);
    return () => clearTimeout(timer);
  }, [
    preparation,
    settingsOnly,
    savedPreferences,
    retrying,
    preferencesReady,
    preferencesError,
    options.data,
    options.isError,
    option,
    active,
  ]);

  const micControl = (
    <Button
      variant="outline"
      aria-label={microphoneMuted ? translateUi("Unmute microphone") : translateUi("Mute microphone")}
      aria-pressed={microphoneMuted}
      disabled={voice.starting}
      onClick={() => {
        void voice.mute(!microphoneMuted);
      }}
    >
      {microphoneMuted ? (
        <MicOff className="h-4 w-4" />
      ) : (
        <Mic className="h-4 w-4" />
      )}
      {microphoneMuted ? translateUi("Unmute") : translateUi("Mute")}
    </Button>
  );
  const endControl = (
    <Button
      variant="destructive"
      onClick={() => {
        void voice.end();
        setMinimized(false);
      }}
    >
      <PhoneOff className="h-4 w-4" />{translateUi("End call")}</Button>
  );
  const tasks = (
    <ul className="mt-3 space-y-2" aria-label={translateUi("Voice tasks")}>
      {voice.snapshot?.tasks.map((t, i) => (
        <li key={t.id} className="flex items-center justify-between gap-2">
          <span className="min-w-0 break-words">
            {t.title?.trim() || translateUi("Request {{value1}}", { value1: i + 1 })} ·{" "}
            {(
              {
                queued: "Queued",
                claimed: "Running",
                awaiting_confirmation: "Needs your OK",
                completed: "Done",
                cancelled: "Cancelled",
                failed: "Failed",
              } as Record<string, string>
            )[t.outcome ?? t.state] ?? t.state}
            {t.progress && (
              <span className="mt-1 block text-13 text-text-secondary">
                {t.progress.detail}
                {t.progress.last_completed_step && (
                  <span className="block">{translateUi("Last finished step: ")}{t.progress.last_completed_step}</span>
                )}
              </span>
            )}
            {t.result_message_id ? (
              <a
                className="ml-1 text-nyx-secondary-400 underline"
                href={`#message-${t.result_message_id}`}
              >{translateUi("result")}</a>
            ) : null}
          </span>
          {!["completed", "cancelled"].includes(t.state) && (
            <Button
              size="sm"
              variant="ghost"
              aria-label={translateUi("Stop request {{value1}}", { value1: i + 1 })}
              onClick={() => {
                void voice.stopTask(t.id);
              }}
            >
              <Square className="h-3 w-3" />{translateUi("Stop")}</Button>
          )}
        </li>
      ))}
    </ul>
  );
  if (onViewChange)
    return (
      <section
        aria-label={settingsOnly ? translateUi("Voice settings") : translateUi("Voice conversation")}
        className="text-14"
      >
        <div className="flex min-h-9 flex-wrap items-center gap-1 border-b border-hairline pb-1.5">
          <span role="status" className="min-w-0 flex-1 text-primary">
            {active
              ? initialConnection
                ? translateUi("Connecting…")
                : status
              : options.isPending
                ? translateUi("Loading voice…")
                : translateUi("Voice")}
            {active && (
              <span
                aria-label={translateUi("Call duration")}
                className="ml-2 font-mono text-13 text-text-tertiary"
              >
                {timer}
              </span>
            )}
          </span>
          {active && (
            <>
              <Button
                size="icon"
                variant="ghost"
                aria-label={
                  microphoneMuted ? translateUi("Unmute microphone") : translateUi("Mute microphone")
                }
                aria-pressed={microphoneMuted}
                disabled={voice.starting}
                onClick={() => void voice.mute(!microphoneMuted)}
              >
                {microphoneMuted ? <MicOff /> : <Mic />}
              </Button>
              <Button
                size="icon"
                variant="ghost"
                aria-label={
                  voice.speakerMuted ? translateUi("Enable speaker") : translateUi("Mute speaker")
                }
                aria-pressed={voice.speakerMuted}
                onClick={() => voice.muteSpeaker(!voice.speakerMuted)}
              >
                {voice.speakerMuted ? <VolumeX /> : <Volume2 />}
              </Button>
            </>
          )}
          <Popover open={settingsOpen} onOpenChange={setSettingsOpen}>
            <PopoverTrigger asChild>
              <Button
                type="button"
                size="icon"
                variant="ghost"
                aria-label={translateUi("Voice settings")}
              >
                <Settings2 />
              </Button>
            </PopoverTrigger>
            <PopoverContent
              side="top"
              align="end"
              className="max-h-[60dvh] w-80 max-w-[calc(100vw-2rem)] space-y-3 overflow-y-auto rounded-2xl p-3 text-14"
              onOpenAutoFocus={(e) => e.preventDefault()}
            >
              <p className="font-medium">{translateUi("Voice settings")}</p>
              <Label className="block min-w-0">{translateUi("Voice source")}<NativeSelect
                  aria-label={translateUi("Voice source")}
                  value={selectionKey}
                  disabled={
                    settingsDisabled || options.isPending || options.isError
                  }
                  onChange={(e) => setSelected(e.target.value)}
                  className="mt-1"
                >
                  {!option && (
                    <option value="">{translateUi("Choose an available source")}</option>
                  )}
                  {choices.map((o) => (
                    <option
                      key={`${o.service_id}:${o.connection_id ?? o.key_source}:${o.model}`}
                      value={`${o.service_id}:${o.connection_id ?? o.key_source}:${o.model}`}
                      disabled={!o.available}
                    >
                      {o.model_label} ·{" "}
                      {o.key_source === "own" ? translateUi("Your key") : translateUi("Platform")}
                      {!o.available ? translateUi(" · unavailable") : ""}
                    </option>
                  ))}
                </NativeSelect>
              </Label>
              <Label className="block min-w-0">{translateUi("Voice")}<NativeSelect
                  aria-label={translateUi("Voice")}
                  value={voiceName ?? ""}
                  disabled={settingsDisabled}
                  onChange={(e) =>
                    preferencesForm.setValue("voice", e.target.value)
                  }
                  className="mt-1"
                >
                  {option?.voice.voices.map((v) => (
                    <option key={v.id} value={v.id}>
                      {v.label}
                    </option>
                  ))}
                </NativeSelect>
              </Label>
              <Label className="block min-w-0">{translateUi("Microphone")}<NativeSelect
                  aria-label={translateUi("Microphone mode")}
                  value={inputMode}
                  disabled={settingsDisabled}
                  onChange={(e) =>
                    preferencesForm.setValue(
                      "input_mode",
                      e.target.value as typeof inputMode,
                    )
                  }
                  className="mt-1"
                >
                  <option value="automatic" disabled={isGrok}>{translateUi("Automatic")}</option>
                  <option value="push_to_talk">{translateUi("Hold to talk")}</option>
                </NativeSelect>
              </Label>
              <Label className="flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={notifyOnCompletion}
                  disabled={settingsDisabled}
                  onChange={(e) =>
                    preferencesForm.setValue(
                      "notify_on_completion",
                      e.target.checked,
                    )
                  }
                />{translateUi("Notify when a task finishes")}</Label>
              <p className="text-text-tertiary">
                {isGrok ? translateUi("Grok requires Hold to talk. ") : ""}{translateUi("Audio goes to")}{" "}
                {isGrok ? translateUi("xAI through NyxID") : translateUi("OpenAI")}{translateUi(". NyxID keeps the transcript, never an audio recording. Use headphones if the assistant hears itself. Calls end after 30 minutes or 3 minutes without user speech. ")}</p>
              {option && <VoiceCreditUsage option={option} />}
              {active && (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => void voice.resumeAudio()}
                >{translateUi("Resume audio")}</Button>
              )}
              {tasks}
            </PopoverContent>
          </Popover>
          <Button
            size="icon"
            variant="ghost"
            className="text-destructive"
            aria-label={
              active
                ? initialConnection
                  ? translateUi("Cancel voice connection")
                  : translateUi("End call")
                : translateUi("Close voice")
            }
            onClick={() => {
              preparation?.close();
              void voice.end();
              if (!active) onClose();
            }}
          >
            <PhoneOff />
          </Button>
        </div>
        {!active && !option && !options.isPending && !options.isError && (
          <p role="alert" className="mt-1 text-destructive">{translateUi("Your selected voice source is unavailable. Choose a source in Voice settings.")}</p>
        )}
        {voice.conflictSession && !active && (
          <div className="mt-2 flex flex-wrap items-center gap-2">
            <p role="status">{translateUi("A call is already active.")}</p>
            {voice.conflictSession.resumable && (
              <Button size="sm" onClick={() => voice.rejoin()}>{translateUi("Rejoin")}</Button>
            )}
            <Button size="sm" variant="ghost" onClick={() => void voice.end()}>{translateUi("End call")}</Button>
          </div>
        )}
        {active && inputMode === "push_to_talk" && (
          <Button
            className="mt-2 w-full touch-none"
            variant={voice.holding ? "primary" : "outline"}
            aria-label={translateUi("Hold to talk")}
            aria-pressed={voice.holding}
            disabled={!canTalk}
            onPointerDown={(e) => {
              if (e.button !== 0) return;
              e.currentTarget.setPointerCapture?.(e.pointerId);
              voice.hold(true);
            }}
            onPointerUp={() => voice.hold(false)}
            onPointerCancel={() => voice.hold(false)}
            onLostPointerCapture={() => voice.hold(false)}
            onBlur={() => voice.hold(false)}
            onKeyDown={(e) => {
              if (e.key === " " || e.key === "Enter") {
                e.preventDefault();
                if (!e.repeat) voice.hold(true);
              }
            }}
            onKeyUp={() => voice.hold(false)}
          >
            <Mic className="size-4" />{translateUi("Hold to talk")}</Button>
        )}
        {(voice.error || settingsError || loadingError) && (
          <p role="alert" className="mt-1 text-destructive">
            {settingsError ||
              voice.error ||
              (preferencesError
                ? translateUi("Voice preferences could not be loaded. Check your connection and try again.")
                : translateUi("Voice options could not be loaded. Check your connection and try again."))}
          </p>
        )}
        {retryControl}
        {!active &&
          voice.error &&
          option?.available &&
          !settingsDisabled &&
          !loadingError &&
          !preparingCapture &&
          !voice.conflictSession && (
            <Button size="sm" variant="outline" onClick={() => void start()}>
              {startNewCall ? translateUi("Start a new call") : translateUi("Retry voice")}
            </Button>
          )}
        {voice.snapshot?.session.idle_warning && (
          <p role="status" className="mt-1 text-warning">{translateUi("Speak to keep this call open. It will end shortly.")}</p>
        )}
      </section>
    );
  if (minimized && active)
    return (
      <section
        aria-label={translateUi("Minimized voice call")}
        className="fixed bottom-6 right-4 z-40 flex max-w-[calc(100vw-2rem)] flex-wrap items-center gap-2 rounded-xl border border-border bg-card p-3 shadow-lg"
      >
        {!settingsOnly && (
          <>
            {agent?<AgentAvatar agent={agent} size="xl" mood={avatarMood} animated/>:null}<span role="status">{status}</span>
            <span aria-label={translateUi("Call duration")} className="font-mono tabular-nums">
              {timer}
            </span>
          </>
        )}
        {inputMode === "push_to_talk" && (
          <Button
            aria-label={translateUi("Hold to talk")}
            disabled={!canTalk}
            aria-pressed={voice.holding}
            onPointerDown={(e) => {
              e.currentTarget.setPointerCapture(e.pointerId);
              voice.hold(true);
            }}
            onPointerUp={() => voice.hold(false)}
            onPointerCancel={() => voice.hold(false)}
            onBlur={() => voice.hold(false)}
            onKeyDown={(e) => {
              if (e.key === " " || e.key === "Enter") {
                e.preventDefault();
                if (!e.repeat) voice.hold(true);
              }
            }}
            onKeyUp={() => voice.hold(false)}
          >
            <Mic className="h-4 w-4" />
          </Button>
        )}
        {micControl}
        {endControl}
        <Button
          variant="ghost"
          aria-label={translateUi("Restore voice panel")}
          onClick={() => setMinimized(false)}
        >
          <Maximize2 className="h-4 w-4" />
        </Button>
        {voice.snapshot?.session.idle_warning && (
          <p role="status" className="w-full">{translateUi("Speak to keep this call open.")}</p>
        )}
        {voice.error && (
          <p role="alert" className="w-full text-destructive">
            {voice.error}
          </p>
        )}
      </section>
    );
  return (
    <section
      aria-label={settingsOnly ? translateUi("Voice settings") : translateUi("Voice conversation")}
      className="max-h-[50dvh] overflow-y-auto rounded-xl border border-border bg-card p-3 text-14 shadow-sm"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="type-card-title">
          {settingsOnly ? translateUi("Voice settings") : translateUi("Talk to your assistant")}
        </h2>
        {!settingsOnly && (
          <>
            <span role="status">{status}</span>
            <span aria-label={translateUi("Call duration")} className="font-mono tabular-nums">
              {timer}
            </span>
          </>
        )}
        {active && (
          <Button
            variant="ghost"
            aria-label={translateUi("Minimize voice call")}
            onClick={() => {
              voice.hold(false);
              setMinimized(true);
            }}
          >
            <Minimize2 className="h-4 w-4" />
          </Button>
        )}
        <Button
          variant="ghost"
          size="sm"
          onClick={() => {
            void voice.end();
            onClose();
          }}
        >{translateUi("Close")}</Button>
      </div>
      {!settingsOnly&&agent&&avatarsEnabled?<div className="py-3"><VoiceRippleBanner config={resolveAvatar(agent)} kind={agent.kind} name={agent.display_name?.trim()||agent.name} connection={process.connection} status={translateUi(process.state==='listening'?'Listening':process.state==='speaking'?'Speaking':status)} inputAccepting={voice.connected&&!voice.starting&&!!voice.inputAccepting} outputPlaying={voice.connected&&!voice.speakerMuted&&voice.activity.output>0} outputLevel={voice.activity.output}/></div>:null}
      {settingsOnly && (
        <p className="mt-2 text-muted-foreground">{translateUi("Saved for your account across conversations. Changes apply to your next call.")}</p>
      )}
      {!active && (
        <p className="mt-2 text-muted-foreground">{translateUi("Audio goes to ")}{isGrok ? translateUi("xAI through NyxID") : translateUi("OpenAI")}{translateUi(". NyxID keeps the transcript, never an audio recording. Calls end after 30 minutes or 3 minutes without user speech. ")}</p>
      )}
      {voice.conflictSession && !active && (
        <div className="mt-4 rounded-lg border border-warning/40 p-3">
          <p role="status">{translateUi("A voice call is already active in this conversation.")}</p>
          <div className="mt-2 flex gap-2">
            {voice.conflictSession.resumable && (
              <Button onClick={() => voice.rejoin()}>{translateUi("Rejoin")}</Button>
            )}
            <Button variant="destructive" onClick={() => void voice.end()}>{translateUi("End call")}</Button>
          </div>
        </div>
      )}
      {isGrok && (
        <p className="mt-2 text-muted-foreground">{translateUi("Grok private beta: Hold to talk, with headphones recommended. Automatic speaker mode is awaiting verification.")}</p>
      )}
      {!active && (
        <div className="mt-4 flex flex-wrap gap-3">
          <Label className="block min-w-0 flex-1 basis-48">{translateUi("Voice source")}<NativeSelect
              aria-label={translateUi("Voice source")}
              value={selectionKey}
              disabled={
                settingsDisabled || options.isPending || options.isError
              }
              onChange={(e) => setSelected(e.target.value)}
              className="mt-1"
            >
              {!option && (
                <option value="" disabled>{translateUi("Choose a voice source")}</option>
              )}
              {choices.map((o) => (
                <option
                  key={`${o.service_id}:${o.connection_id ?? o.key_source}:${o.model}`}
                  disabled={!o.available}
                  value={`${o.service_id}:${o.connection_id ?? o.key_source}:${o.model}`}
                >
                  {o.model_label} ·{" "}
                  {o.key_source === "own" ? translateUi("Your key") : translateUi("Platform key")}
                  {!o.available ? translateUi(" (not available yet)") : ""}
                </option>
              ))}
            </NativeSelect>
          </Label>
          <Label className="block min-w-0 flex-1 basis-48">{translateUi("Voice")}<NativeSelect
              aria-label={translateUi("Voice")}
              value={voiceName ?? ""}
              disabled={settingsDisabled}
              onChange={(e) =>
                preferencesForm.setValue("voice", e.target.value)
              }
              className="mt-1"
            >
              {option?.voice.voices.map((v) => (
                <option key={v.id} value={v.id}>
                  {v.label}
                </option>
              ))}
            </NativeSelect>
          </Label>
          <Label className="block min-w-0 flex-1 basis-48">{translateUi("Microphone")}<NativeSelect
              aria-label={translateUi("Microphone mode")}
              value={inputMode}
              disabled={settingsDisabled}
              onChange={(e) =>
                preferencesForm.setValue(
                  "input_mode",
                  e.target.value as typeof inputMode,
                )
              }
              className="mt-1"
            >
              <option value="push_to_talk">{translateUi("Hold to talk")}</option>
              <option value="automatic" disabled={isGrok}>{translateUi("Automatic")}{isGrok ? translateUi(" (not available in Grok beta)") : ""}
              </option>
            </NativeSelect>
          </Label>
        </div>
      )}
      {!active && (
        <Label className="mt-3 flex items-center gap-2">
          <input
            type="checkbox"
            checked={notifyOnCompletion}
            disabled={settingsDisabled}
            onChange={(event) =>
              preferencesForm.setValue(
                "notify_on_completion",
                event.target.checked,
              )
            }
          />{translateUi("Notify when tasks finish after this call (no message preview)")}</Label>
      )}
      {!active && option && <VoiceCreditUsage option={option} />}
      {settingsError && (
        <p role="alert" className="mt-3 text-destructive">
          {translateUi(settingsError)}
        </p>
      )}
      {(!option || !option.available) && options.isSuccess && (
        <p role="status" className="mt-3">{translateUi("Select an available voice source to start. Your saved choice may no longer be available.")}</p>
      )}
      {voice.error && (
        <p role="alert" className="mt-3 text-destructive">
          {voice.error}
        </p>
      )}
      {loadingError && (
        <p role="alert" className="mt-3 text-destructive">
          {preferencesError
            ? translateUi("Voice preferences could not be loaded.")
            : translateUi("Voice options could not be loaded.")}
        </p>
      )}
      {retryControl}
      {voice.snapshot?.session.idle_warning && (
        <p role="status" className="mt-3 text-warning">{translateUi("Speak to keep this call open. It will end shortly.")}</p>
      )}
      <div className="mt-4 flex flex-wrap gap-2">
        {settingsOnly ? (
          <Button
            variant="primary"
            disabled={!option?.available || settingsDisabled || options.isError}
            onClick={() => void saveSettings()}
          >
            {saving ? translateUi("Saving…") : translateUi("Save voice settings")}
          </Button>
        ) : !active ? (
          <Button
            variant="primary"
            disabled={!option?.available || settingsDisabled || options.isError}
            onClick={() => {
              void start();
            }}
          >
            <Mic className="h-4 w-4" />
            {startNewCall
              ? translateUi("Start a new call")
              : translateUi("Start voice")}
          </Button>
        ) : (
          <>
            {inputMode === "push_to_talk" && (
              <Button
                disabled={!canTalk}
                aria-pressed={voice.holding}
                onPointerDown={(e) => {
                  e.currentTarget.setPointerCapture(e.pointerId);
                  voice.hold(true);
                }}
                onPointerUp={() => voice.hold(false)}
                onPointerCancel={() => voice.hold(false)}
                onBlur={() => voice.hold(false)}
                onKeyDown={(e) => {
                  if (e.key === " " || e.key === "Enter") {
                    e.preventDefault();
                    if (!e.repeat) voice.hold(true);
                  }
                }}
                onKeyUp={() => voice.hold(false)}
              >
                <Mic className="h-4 w-4" />{translateUi("Hold to talk")}</Button>
            )}
            {micControl}
            <Button
              variant="outline"
              aria-label={
                voice.speakerMuted ? translateUi("Enable speaker") : translateUi("Mute speaker")
              }
              aria-pressed={voice.speakerMuted}
              onClick={() => voice.muteSpeaker(!voice.speakerMuted)}
            >
              {voice.speakerMuted ? (
                <VolumeX className="h-4 w-4" />
              ) : (
                <Volume2 className="h-4 w-4" />
              )}{translateUi("Speaker")}</Button>
            <Button
              variant="outline"
              onClick={() => {
                void voice.resumeAudio();
              }}
            >
              <Volume2 className="h-4 w-4" />{translateUi("Resume audio")}</Button>
            {endControl}
          </>
        )}
      </div>
      <p className="mt-2 text-muted-foreground">{translateUi("If the assistant hears its own voice, use headphones or Hold to talk.")}</p>
      {!settingsOnly && !onViewChange && (
        <div className="mt-4 grid gap-3 sm:grid-cols-2">
          {(["user", "assistant"] as const).map((speaker) => (
            <div
              key={speaker}
              role="log"
              aria-live="polite"
              aria-label={
                speaker === "user" ? translateUi("Your captions") : translateUi("Assistant captions")
              }
              className="max-h-48 space-y-2 overflow-y-auto"
            >
              <h3 className="font-medium">
                {speaker === "user" ? translateUi("You") : translateUi("Assistant")}
              </h3>
              {voice.snapshot?.captions
                .filter((c) => c.speaker === speaker)
                .map((c) => (
                  <p key={c.id}>
                    {c.text}
                    {c.sealed && !c.complete ? translateUi(" (interrupted)") : ""}
                  </p>
                ))}
            </div>
          ))}
        </div>
      )}
      {!settingsOnly && tasks}
    </section>
  );
}
