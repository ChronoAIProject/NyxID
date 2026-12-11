import { localizedError } from "../../../i18n/localizedError";
import { translateApp } from "../../../i18n/appTranslation";
import {
  isCurrentVoiceSession,
  openAIControlRetryDelaysMs,
  voiceHeartbeatWindowMs,
} from "../../../../../shared/openaiVoiceRecovery";
import {
  voicePreferencesSchema,
  voiceSessionSchema,
  voiceSnapshotSchema,
  voiceStartedSchema,
  voiceStartFailureSchema,
  type VoiceControlRequest,
  type VoicePreferences,
  type VoiceProtocol,
  type VoiceSession,
  type VoiceSnapshot,
  type VoiceStartRequest,
} from "./voiceContracts";
import { ApiError } from "../../../lib/api/ApiError";
import { discoverActiveVoiceCall } from "./voiceActiveCall";
import { withVoiceRequestDeadline } from "./voiceRequestDeadline";
import {
  voiceStartError,
  voiceStartRecovery,
  type VoiceStartRecovery,
  type VoiceStartStep,
} from "./voiceStartError";

export type VoiceMediaEvent =
  | { type: "provider-ready" }
  | { type: "playback-blocked" }
  | { type: "pcm"; bytes: ArrayBuffer }
  /** Mic and playback loudness, 0..1, about 20 Hz while either changes. */
  | { type: "level"; input: number; output: number }
  | { type: "error"; message: string; providerDisconnected?: boolean };

/** Ephemeral device media only; this adapter never receives account credentials. */
export interface VoiceMediaAdapter {
  prepare(protocol: VoiceProtocol, signal: AbortSignal): Promise<string>;
  answer(sdp: string): Promise<void>;
  setInput(enabled: boolean): void;
  hold(pressed: boolean): void;
  muteSpeaker(muted: boolean): void;
  resume(): Promise<void>;
  enqueue(bytes: ArrayBuffer, endMs: number): void;
  flush(): void;
  playback(): { playback_ms: number; playback_audible: boolean };
  /** Transfer quiet native transport to this call's bounded End cleanup owner. */
  beginEndDrain?(): void;
  close(): void;
  subscribe(listener: (event: VoiceMediaEvent) => void): () => void;
}

export interface VoiceControlSocket {
  readyState: number;
  bufferedAmount: number;
  binaryType: string;
  onopen?: (() => void) | null;
  onmessage: ((event: { data: unknown }) => void) | null;
  onclose: (() => void) | null;
  onerror: (() => void) | null;
  send(data: string | ArrayBuffer): void;
  close(): void;
}

export interface AssistantVoiceApi {
  start(
    conversationId: string,
    input: VoiceStartRequest,
    signal?: AbortSignal,
  ): Promise<unknown>;
  active(conversationId: string, signal?: AbortSignal): Promise<unknown>;
  accountActive?(
    conversationId: string,
    signal?: AbortSignal,
  ): Promise<unknown>;
  status?(
    conversationId: string,
    sessionId: string,
    signal?: AbortSignal,
  ): Promise<unknown>;
  control(
    conversationId: string,
    sessionId: string,
    input: VoiceControlRequest,
    signal?: AbortSignal,
  ): Promise<unknown>;
  cancelRequest(
    conversationId: string,
    requestId: string,
    signal?: AbortSignal,
  ): Promise<unknown>;
}

export interface VoiceClientClock {
  now?(): number;
  setInterval(callback: () => void, ms: number): unknown;
  clearInterval(handle: unknown): void;
  setTimeout(callback: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

export interface AssistantVoiceClientOptions {
  conversationId: string;
  media: VoiceMediaAdapter;
  api: AssistantVoiceApi;
  createSocket(path: string, signal: AbortSignal): Promise<VoiceControlSocket>;
  onSnapshot(snapshot: VoiceSnapshot): void;
  /** Provider and authoritative controls are ready, independently of mic mode. */
  onReady?(): void;
  onReconnecting?(reconnecting: boolean): void;
  /** Mirrors the capture gate applied to the media adapter, independently of readiness. */
  onInputChanged?(enabled: boolean): void;
  onError(
    message: string,
    recovery?: VoiceStartRecovery,
    kind?: "conflict" | "playback",
    source?: () => string,
  ): void;
  onClosed?(): void;
  /** Durable cleanup ownership; may settle after this view has unmounted. */
  onCleanup?(
    session: VoiceSession | null,
    unknown: boolean,
    conversationId?: string,
  ): void;
  onConflict?(
    session: VoiceSession | null,
    conversationId?: string,
    unknown?: boolean,
  ): void;
  randomId?(): string;
  clock?: VoiceClientClock;
}

const defaultClock = {
  now: () => performance.now(),
  setInterval: (callback, ms) => setInterval(callback, ms),
  clearInterval: (handle) =>
    clearInterval(handle as ReturnType<typeof setInterval>),
  setTimeout: (callback, ms) => setTimeout(callback, ms),
  clearTimeout: (handle) =>
    clearTimeout(handle as ReturnType<typeof setTimeout>),
} satisfies VoiceClientClock;

const simulatorMicrophoneMessage =
  "A test microphone is active. Select a real microphone and try again.";

// The media bridge can spend 15 s loading and another 20 s preparing audio.
// Server admission and socket authentication have their own independent budgets.
const MEDIA_START_TIMEOUT_MS = 40_000;
const SERVER_START_TIMEOUT_MS = 30_000;
const TRANSPORT_START_TIMEOUT_MS = 15_000;

/** One explicit call attempt. It never retries a POST or silently restarts audio. */
export class AssistantVoiceClient {
  private readonly abort = new AbortController();
  private readonly mediaAbort = new AbortController();
  private readonly clock: VoiceClientClock;
  private readonly randomId: () => string;
  private readonly unsubscribe: () => void;
  private closed = false;
  private disposed = false;
  private onDrainSnapshot?: (snapshot: VoiceSnapshot) => void;
  private attempted = false;
  private started = false;
  private ready = false;
  private readyNotified = false;
  private mediaDisconnected = false;
  private held = false;
  private inputEnabled = false;
  private speakerMuted = false;
  private revision = 0;
  private protocol: VoiceProtocol = "openai_live";
  private preferences?: VoicePreferences;
  private session?: VoiceSession;
  private snapshot?: VoiceSnapshot;
  private socket?: VoiceControlSocket;
  private heartbeat?: unknown;
  private lastHeartbeatAt?: number;
  private reconnectDeadline?: number;
  private reconnectTimeout?: unknown;
  private reconnectTimer?: unknown;
  private reconnectAttempt = 0;
  private readinessTimeout?: unknown;
  private pendingAudio?: { endMs: number; discard: boolean };
  private controlPending = false;
  private pendingMute?: boolean;
  private readonly endingSessions = new Set<string>();
  private endPromise?: Promise<void>;
  private outstandingEnd?: VoiceSession;
  private startInFlight = false;

  constructor(private readonly options: AssistantVoiceClientOptions) {
    this.clock = options.clock ?? defaultClock;
    this.randomId = options.randomId ?? (() => crypto.randomUUID());
    this.unsubscribe = options.media.subscribe((event) => this.onMedia(event));
    options.media.setInput(false);
  }

  get isClosed() {
    return this.closed;
  }

  get pendingEnd() {
    return this.outstandingEnd;
  }

  get pendingStart() {
    return this.startInFlight;
  }

  recoverControlConnection(): boolean {
    if (this.closed || this.mediaDisconnected || this.protocol !== "openai_live" || !this.readyNotified)
      return false;
    if (this.socket && this.reconnectDeadline === undefined)
      this.controlDisconnected(this.socket);
    return true;
  }

  private path() {
    return `/assistant/nyxagent/conversations/${this.options.conversationId}/voice-sessions`;
  }

  private async startupOperation<T>(
    operation: (signal: AbortSignal) => Promise<T>,
    timeoutMs: number,
    lateResult?: (value: T) => void | Promise<void>,
    lifetime: AbortSignal = this.abort.signal,
  ): Promise<T> {
    const controller = new AbortController();
    const interrupted = () => controller.abort();
    lifetime.addEventListener("abort", interrupted, { once: true });
    if (lifetime.aborted) controller.abort();
    let request: Promise<T>;
    try {
      request = controller.signal.aborted
        ? Promise.reject(
            Object.assign(new Error("cancelled"), { name: "AbortError" }),
          )
        : operation(controller.signal);
    } catch (error) {
      request = Promise.reject(error);
    }
    // Native adapters and a committed POST may still finish after cancellation.
    // Keep ownership of those results after the foreground await has settled.
    void request
      .then(
        (value) => {
          if ((controller.signal.aborted || this.closed) && lateResult)
            return lateResult(value);
        },
        () => {},
      )
      .catch(() => {});
    try {
      return await withVoiceRequestDeadline(
        controller,
        () => request,
        timeoutMs,
      );
    } finally {
      // Completed media still belongs to the call's cancellation lifetime.
      // Successful stages retain their once-listener until dispose aborts it.
      if (controller.signal.aborted)
        lifetime.removeEventListener("abort", interrupted);
    }
  }

  private async closeLateStart(raw: unknown) {
    if (!raw || typeof raw !== "object" || !("session" in raw)) return;
    const owned = voiceSessionSchema.safeParse(raw.session);
    if (!owned.success) return;
    if (this.endingSessions.has(owned.data.id)) return;
    this.session = owned.data;
    await this.endRemote(owned.data);
  }

  private async startOnServer(input: VoiceStartRequest): Promise<unknown> {
    // Once dispatched, creation owns its deadline independently of local End.
    // The late-result callback retains the exact identity for durable cleanup.
    const request = this.startupOperation(
      (signal) =>
        this.options.api.start(this.options.conversationId, input, signal),
      SERVER_START_TIMEOUT_MS,
      (value) => this.closeLateStart(value),
      new AbortController().signal,
    );
    void request
      .then(
        (value) => {
          this.startInFlight = false;
          if (this.closed) return this.closeLateStart(value);
        },
        async () => {
          this.startInFlight = false;
          if (this.closed && !this.session) await this.observeUncertainStart();
        },
      )
      .catch(() => {});
    let rejectInterrupted!: (error: Error) => void;
    const interrupted = new Promise<never>((_, reject) => {
      rejectInterrupted = reject;
    });
    const onAbort = () =>
      rejectInterrupted(
        Object.assign(new Error("cancelled"), { name: "AbortError" }),
      );
    this.abort.signal.addEventListener("abort", onAbort, { once: true });
    if (this.abort.signal.aborted) onAbort();
    try {
      return await Promise.race([request, interrupted]);
    } finally {
      this.abort.signal.removeEventListener("abort", onAbort);
    }
  }

  async start(
    preferences: VoicePreferences,
    protocol: VoiceProtocol = "openai_live",
  ): Promise<void> {
    if (this.attempted || this.closed) return;
    this.attempted = true;
    this.protocol = protocol;
    let requested = false;
    let step: VoiceStartStep = "response";
    try {
      const requestedPreferences = voicePreferencesSchema.parse(preferences);
      this.preferences = requestedPreferences;
      if (
        protocol === "xai_realtime" &&
        preferences.input_mode !== "push_to_talk"
      ) {
        this.fail(
          () => (translateApp("Grok voice requires Hold to talk and headphones.")),
        );
        return;
      }
      step = "microphone";
      const sdp = await this.startupOperation(
        (signal) => this.options.media.prepare(protocol, signal),
        MEDIA_START_TIMEOUT_MS,
        () => this.options.media.close(),
        this.mediaAbort.signal,
      );
      if (this.closed) {
        this.options.media.close();
        return;
      }
      if (protocol === "openai_live" && !sdp.trim()) {
        this.fail(
          () => (translateApp("Voice media could not be prepared. Please try again.")),
        );
        return;
      }
      requested = true;
      this.startInFlight = true;
      step = "server";
      this.startRequestId = this.randomId();
      const raw = await this.startOnServer({
        client_request_id: this.startRequestId,
        preferences: requestedPreferences,
        sdp_offer: protocol === "xai_realtime" ? "" : sdp,
      });
      step = "response";
      if (raw && typeof raw === "object" && "session" in raw) {
        const ownSession = voiceSessionSchema.safeParse(raw.session);
        if (ownSession.success) this.session = ownSession.data;
      }
      const result = voiceStartedSchema.parse(raw);
      this.session = result.session;
      if (this.closed) {
        await this.endRemote(result.session);
        return;
      }
      if (protocol === "openai_live") {
        if (!result.sdp_answer.trim()) {
          this.fail(() => (voiceStartError(undefined, "response")));
          return;
        }
        step = "webrtc";
        await this.startupOperation(
          () => this.options.media.answer(result.sdp_answer),
          MEDIA_START_TIMEOUT_MS,
          () => this.options.media.close(),
          this.mediaAbort.signal,
        );
      } else this.started = true;
      if (this.closed) return;
      step = "transport";
      await this.openControls();
    } catch (error) {
      // The dispatched POST still owns settlement and late-session cleanup.
      if (this.closed && step === "server") return;
      if (
        !this.closed &&
        error instanceof Error &&
        error.name === "VoiceRequestTimeoutError"
      )
        this.fail(() => (voiceStartError(error, step)));
      // A cancelled attempt can still return an owned session with a malformed
      // answer. Its validated identity remains enough to end that call, even
      // though the closed client must not publish errors or observe another one.
      if (this.closed && this.session) {
        await this.endRemote(this.session);
        return;
      }
      // A lost response does not establish whether the POST committed. Observe once;
      // never repeat creation, or end an unrelated pre-existing session on a 409.
      const active =
        requested && !this.session ? await this.observeUncertainStart() : null;
      if (!this.closed) {
        const conflict =
          typeof error === "object" &&
          error !== null &&
          (("statusCode" in error && error.statusCode === 409) ||
            ("status" in error && error.status === 409));
        this.fail(
          () => (conflict
            ? active
              ? active.session.end_requested ||
                active.session.state === "closing"
                ? translateApp(
                    "The previous voice call is finishing. You can continue with text.",
                  )
                : translateApp(
                    "Another voice call is active. End it before starting a new call.",
                  )
              : translateApp(
                  "Voice state changed before the call could start. Check call status and try again.",
                )
            : step === "microphone" &&
                error instanceof Error &&
                error.message === translateApp(simulatorMicrophoneMessage)
              ? translateApp(simulatorMicrophoneMessage)
              : voiceStartError(error, step)),
          conflict ? undefined : voiceStartRecovery(error, step),
          conflict ? "conflict" : undefined,
        );
      }
    }
  }

  private startRequestId?: string;

  private async observeUncertainStart() {
    const controller = new AbortController();
    const interrupted = () => controller.abort();
    // A late POST may settle after local End. Its bounded metadata recovery
    // still belongs to onCleanup, while an in-view lookup follows local cancel.
    if (!this.closed)
      this.abort.signal.addEventListener("abort", interrupted, { once: true });
    try {
      const active = await withVoiceRequestDeadline(controller, () =>
        discoverActiveVoiceCall(
          this.options.api,
          this.options.conversationId,
          controller.signal,
        ),
      );
      // A late POST response may have established exact ownership while this
      // metadata read was in flight. Its durable End owns recovery from now on.
      if (this.session) return null;
      if (
        active?.session.client_request_id &&
        active.session.client_request_id === this.startRequestId
      ) {
        this.session = active.session;
        await this.endRemote(active.session);
        return null;
      }
      if (!this.closed)
        this.options.onConflict?.(
          active?.session ?? null,
          active?.conversationId,
        );
      else
        this.options.onCleanup?.(
          active?.session ?? null,
          false,
          active?.conversationId,
        );
      return active;
    } catch {
      if (this.session) return null;
      if (!this.closed) this.options.onConflict?.(null, undefined, true);
      else this.options.onCleanup?.(null, true);
      return null;
    } finally {
      this.abort.signal.removeEventListener("abort", interrupted);
      controller.abort();
    }
  }

  private async openControls() {
    const session = this.session;
    if (!session || this.closed || this.recoveryExpired()) return;
    const timeout = this.reconnectDeadline === undefined
      ? TRANSPORT_START_TIMEOUT_MS
      : Math.min(TRANSPORT_START_TIMEOUT_MS, this.reconnectDeadline - this.now());
    const socket = await this.startupOperation(
      (signal) =>
        this.options.createSocket(
          `${this.path()}/${session.id}/stream`,
          signal,
        ),
      timeout,
      (late) => late.close(),
    );
    if (this.closed || this.recoveryExpired()) {
      socket.close();
      return;
    }
    this.lastHeartbeatAt ??= this.now();
    this.socket = socket;
    socket.binaryType = "arraybuffer";
    socket.onopen = () => {
      if (this.closed || this.socket !== socket) return;
      this.updateInput();
      this.notifyReady();
    };
    socket.onmessage = ({ data }) => {
      if (this.socket !== socket) return;
      if (this.closed) {
        // Only authoritative snapshots can settle an explicit End. Audio and
        // provider readiness never regain authority during this quiet drain.
        if (this.onDrainSnapshot && typeof data === "string") {
          try {
            this.onDrainSnapshot(voiceSnapshotSchema.parse(JSON.parse(data)));
          } catch {
            /* Keep the last verified cleanup target until the deadline. */
          }
        }
        return;
      }
      if (!this.recoveryExpired()) this.onMessage(data);
    };
    const disconnected = () => this.controlDisconnected(socket);
    socket.onclose = disconnected;
    socket.onerror = disconnected;
    if (this.reconnectDeadline === undefined) {
      this.readinessTimeout = this.clock.setTimeout(() => {
        if (!this.closed)
          this.fail(() => translateApp(
            "Voice connection timed out. Start a new call to reconnect.",
          ));
      }, TRANSPORT_START_TIMEOUT_MS);
    }
    this.heartbeat = this.clock.setInterval(() => this.sendHeartbeat(), 1000);
  }

  private now() {
    return this.clock.now?.() ?? defaultClock.now();
  }

  private controlDisconnected(socket: VoiceControlSocket) {
    if (this.closed || this.socket !== socket || this.mediaDisconnected) return;
    if (this.protocol !== "openai_live" || !this.readyNotified) {
      this.failControlRecovery();
      return;
    }
    this.ready = false;
    this.closeControls();
    const firstLoss = this.reconnectDeadline === undefined;
    const deadline = this.reconnectDeadline ??
      (this.lastHeartbeatAt ?? this.now()) + voiceHeartbeatWindowMs;
    this.reconnectDeadline = deadline;
    this.releaseHeldInput();
    this.applyInput(false);
    if (this.closed || this.mediaDisconnected || this.recoveryExpired()) return;
    if (firstLoss) {
      this.reconnectTimeout = this.clock.setTimeout(
        () => this.failControlRecovery(), deadline - this.now(),
      );
      this.options.onReconnecting?.(true);
    }
    this.scheduleReconnect();
  }

  private scheduleReconnect() {
    if (this.closed || this.recoveryExpired()) return;
    const delay = openAIControlRetryDelaysMs[this.reconnectAttempt++];
    if (delay === undefined) {
      this.failControlRecovery();
      return;
    }
    this.reconnectTimer = this.clock.setTimeout(() => {
      this.reconnectTimer = undefined;
      if (this.recoveryExpired()) return;
      void this.openControls().catch(() => this.scheduleReconnect());
    }, delay);
  }

  private recoveryExpired() {
    if (this.reconnectDeadline === undefined || this.now() < this.reconnectDeadline) return false;
    this.failControlRecovery();
    return true;
  }

  private failControlRecovery() {
    this.fail(() => translateApp("Voice connection lost. Start a new call to reconnect."));
  }

  private clearReconnect() {
    if (this.reconnectTimer !== undefined) this.clock.clearTimeout(this.reconnectTimer);
    if (this.reconnectTimeout !== undefined) this.clock.clearTimeout(this.reconnectTimeout);
    this.reconnectTimer = this.reconnectTimeout = undefined;
    this.reconnectDeadline = undefined;
    this.reconnectAttempt = 0;
  }

  private onMedia(event: VoiceMediaEvent) {
    if (this.closed) return;
    if (event.type === "provider-ready") {
      this.started = true;
      this.updateInput();
      this.notifyReady();
    } else if (event.type === "playback-blocked") {
      this.publishError(
        () => (translateApp("Tap Resume audio to hear the assistant.")),
        undefined,
        "playback",
      );
    } else if (event.type === "error") {
      // Media exception strings may include device/provider details. Keep UI bounded.
      const message = () =>
        event.message === translateApp(simulatorMicrophoneMessage)
          ? translateApp(simulatorMicrophoneMessage)
          : translateApp(
              "Voice media stopped. Check microphone permission and start a new call.",
            );
      if (event.providerDisconnected && this.readyNotified && this.reconnectDeadline === undefined)
        void this.observeProviderDisconnect(message);
      else this.fail(message);
    } else if (
      event.type === "pcm" &&
      this.protocol === "xai_realtime" &&
      this.inputEnabled
    ) {
      const bytes = event.bytes;
      if (
        !bytes.byteLength ||
        bytes.byteLength > 1920 ||
        bytes.byteLength % 2
      ) {
        this.fail(
          () => (translateApp("Voice audio could not be verified. Start a new call.")),
        );
        return;
      }
      if ((this.socket?.bufferedAmount ?? 0) > 96_000) {
        this.fail(
          () => (translateApp(
            "Voice connection is too slow. Start a new call to reconnect.",
          )),
        );
        return;
      }
      this.send(bytes);
    }
  }

  private onMessage(data: unknown) {
    try {
      if (data instanceof ArrayBuffer) {
        const frame = this.pendingAudio;
        this.pendingAudio = undefined;
        if (
          this.protocol !== "xai_realtime" ||
          !frame ||
          !data.byteLength ||
          data.byteLength > 1920 ||
          data.byteLength % 2
        )
          throw localizedError("Invalid PCM frame");
        if (!frame.discard) this.options.media.enqueue(data, frame.endMs);
        return;
      }
      if (typeof data !== "string" || data.length > 262_144)
        throw localizedError("Invalid voice event");
      const event: unknown = JSON.parse(data);
      if (!event || typeof event !== "object" || !("type" in event))
        throw localizedError("Invalid voice event");
      if (event.type === "audio" || event.type === "audio_flush") {
        if (this.protocol !== "xai_realtime" || !("generation" in event))
          throw localizedError("Unexpected voice audio");
        if (event.type === "audio_flush") {
          if (event.generation === this.session?.generation) {
            this.options.media.flush();
            this.pendingAudio = undefined;
          }
          return;
        }
        if (
          this.pendingAudio ||
          !("end_ms" in event) ||
          !Number.isSafeInteger(event.end_ms) ||
          (event.end_ms as number) < 0 ||
          (event.end_ms as number) > 1_830_000
        )
          throw localizedError("Invalid playback watermark");
        this.pendingAudio = {
          endMs: event.end_ms as number,
          discard: event.generation !== this.session?.generation,
        };
        return;
      }
      if (event.type === "start_failed") {
        const failure = voiceStartFailureSchema.parse(event).error;
        const error = new ApiError({
          statusCode: 503,
          errorCode: failure.error_code,
          errorKey: failure.error,
          message: failure.message,
          details: failure.details,
        });
        this.fail(
          () => (voiceStartError(error, "server")),
          voiceStartRecovery(error, "server"),
        );
        return;
      }
      const snapshot = voiceSnapshotSchema.parse(event);
      if (!this.session || !isCurrentVoiceSession(snapshot.session, this.session))
        return;
      const generationChanged =
        snapshot.session.generation !== this.session.generation;
      if (generationChanged) {
        this.pendingAudio = undefined;
        this.options.media.flush();
      }
      if (generationChanged || this.inputBlocked(snapshot.session))
        this.releaseHeldInput();
      this.session = snapshot.session;
      this.snapshot = snapshot;
      const recovered = this.reconnectDeadline !== undefined &&
        snapshot.session.state === "active" && !snapshot.session.end_requested;
      this.ready = true;
      if (recovered) {
        if (!this.sendHeartbeat(true)) return;
        this.clearReconnect();
      }
      this.updateInput();
      this.options.onSnapshot(snapshot);
      if (recovered && !this.closed) this.options.onReconnecting?.(false);
      this.notifyReady();
      if (
        snapshot.session.state === "closed" ||
        snapshot.session.state === "failed"
      ) {
        if (snapshot.session.end_reason === "server_update")
          this.publishError(
            () => (translateApp(
              "The call ended during a server update. Start a new call.",
            )),
          );
        else if (this.protocol === "openai_live" && snapshot.session.end_reason === "client_lost")
          this.publishError(() => translateApp("Voice connection lost. Start a new call to reconnect."));
        this.dispose();
      }
    } catch {
      if (this.reconnectDeadline !== undefined && this.socket) {
        this.controlDisconnected(this.socket);
        return;
      }
      this.fail(
        () => (translateApp("Voice state could not be verified. Start a new call.")),
      );
    }
  }

  private inputBlocked(session: VoiceSession | undefined) {
    return (
      this.mediaDisconnected ||
      !session ||
      session.state !== "active" ||
      session.end_requested ||
      session.muted ||
      session.input_muted
    );
  }

  private notifyReady() {
    if (
      this.closed ||
      this.readyNotified ||
      !this.started ||
      !this.ready ||
      this.session?.state !== "active" ||
      this.session.end_requested ||
      this.socket?.readyState !== 1
    )
      return;
    this.readyNotified = true;
    this.clearReadinessTimeout();
    this.options.onReady?.();
  }

  /** Revoked input permission cannot keep a previous physical press latched. */
  private releaseHeldInput() {
    if (!this.held) return;
    this.held = false;
    this.applyInput(false);
    this.options.media.hold(false);
  }

  private applyInput(enabled: boolean) {
    const previous = this.inputEnabled;
    this.inputEnabled = enabled;
    this.options.media.setInput(enabled);
    // Media can synchronously fail and close while applying its gate. Never
    // report the older enable decision after that cleanup has disabled input.
    if (this.inputEnabled === enabled && previous !== enabled)
      this.options.onInputChanged?.(enabled);
  }

  private updateInput() {
    this.applyInput(
      Boolean(
        !this.closed &&
        this.started &&
        this.ready &&
        this.reconnectDeadline === undefined &&
        this.socket?.readyState === 1 &&
        !this.inputBlocked(this.session) &&
        !this.controlPending &&
        (this.preferences?.input_mode === "automatic" || this.held),
      ),
    );
  }

  private send(data: string | ArrayBuffer) {
    if (this.closed) return false;
    const socket = this.socket;
    if (!socket) return false;
    if (socket.readyState === 1) {
      try {
        socket.send(data);
        return true;
      } catch {
        // A send can fail before the close event is delivered.
      }
    }
    this.controlDisconnected(socket);
    return false;
  }

  private sendHeartbeat(confirmingRecovery = false) {
    if (!this.ready || !this.session || this.closed || this.mediaDisconnected ||
      (!confirmingRecovery && this.reconnectDeadline !== undefined))
      return false;
    const playback = this.options.media.playback();
    if (
      !Number.isSafeInteger(playback.playback_ms) ||
      playback.playback_ms < 0 ||
      playback.playback_ms > 1_830_000 ||
      typeof playback.playback_audible !== "boolean"
    ) {
      this.fail(
        () => (translateApp("Voice playback could not be verified. Start a new call.")),
      );
      return false;
    }
    const sent = this.send(
      JSON.stringify({
        type: "heartbeat",
        generation: this.session.generation,
        revision: ++this.revision,
        playback_ms: playback.playback_ms,
        playback_audible: !this.speakerMuted && playback.playback_audible,
      }),
    );
    if (sent) this.lastHeartbeatAt = this.now();
    return sent;
  }

  hold(pressed: boolean): boolean {
    if (this.closed) return false;
    if (this.held === pressed) return this.held;
    if (
      pressed &&
      (!this.ready ||
        this.reconnectDeadline !== undefined ||
        !this.started ||
        this.socket?.readyState !== 1 ||
        this.inputBlocked(this.session) ||
        this.controlPending)
    )
      return false;
    if (!pressed) this.releaseHeldInput();
    if (this.protocol === "xai_realtime") {
      if (
        !this.send(
          JSON.stringify({ type: pressed ? "ptt_begin" : "ptt_commit" }),
        )
      )
        return false;
    }
    this.held = pressed;
    this.options.media.hold(pressed);
    this.updateInput();
    return this.held;
  }

  /**
   * Switch Hands-free / Hold to talk during a call. OpenAI listens for turns
   * itself, so the mode only decides whether the microphone stays open; Grok
   * runs on explicit hold events and stays Hold to talk.
   */
  setInputMode(mode: VoicePreferences["input_mode"]): boolean {
    if (this.closed || !this.preferences) return false;
    if (this.protocol === "xai_realtime" && mode !== "push_to_talk")
      return false;
    if (this.preferences.input_mode === mode) return true;
    if (this.held) this.hold(false);
    this.preferences = { ...this.preferences, input_mode: mode };
    this.updateInput();
    return true;
  }

  muteSpeaker(muted: boolean) {
    if (this.closed) return;
    this.speakerMuted = muted;
    this.options.media.muteSpeaker(muted);
  }

  /** Foreground verification preserves the existing peer, clock and captions. */
  async resync(): Promise<"active" | "ended" | "inconclusive"> {
    if (this.closed || !this.session || !this.options.api.status)
      return "inconclusive";
    const id = this.session.id;
    try {
      const observed = voiceSessionSchema.parse(
        await this.startupOperation(
          (signal) =>
            this.options.api.status!(this.options.conversationId, id, signal),
          5000,
        ),
      );
      if (this.closed || this.session.id !== id) return "inconclusive";
      if (observed.id !== id) return "ended";
      const current = this.session;
      if (
        observed.generation < current.generation ||
        (observed.generation === current.generation &&
          observed.control_revision < current.control_revision)
      )
        return "inconclusive";
      if (
        observed.state === "closed" ||
        observed.state === "failed" ||
        observed.end_requested
      )
        return "ended";
      if (observed.state !== "active") return "inconclusive";
      this.session = observed;
      this.snapshot = {
        type: "snapshot",
        ...this.snapshot,
        session: observed,
        captions: this.snapshot?.captions ?? [],
        tasks: this.snapshot?.tasks ?? [],
      };
      this.options.onSnapshot(this.snapshot);
      this.updateInput();
      this.sendHeartbeat();
      return "active";
    } catch {
      // The existing socket and heartbeat handling remain authoritative during
      // offline, timed-out or otherwise inconclusive foreground status reads.
      return "inconclusive";
    }
  }

  async resumeAudio() {
    if (this.closed) return;
    this.options.media.muteSpeaker(this.speakerMuted);
    try {
      await this.options.media.resume();
    } catch {
      if (!this.closed)
        this.publishError(
          () => (translateApp("Tap Resume audio to hear the assistant.")),
          undefined,
          "playback",
        );
    }
  }

  async mute(muted: boolean) {
    if (!this.session || this.closed) return;
    if (this.controlPending && this.protocol !== "openai_live") return;
    this.pendingMute = muted;
    if (this.controlPending) return;
    this.controlPending = true;
    this.hold(false);
    this.updateInput();
    try {
      while (this.pendingMute !== undefined && this.session && !this.closed) {
        const desiredMute = this.pendingMute;
        this.pendingMute = undefined;
        try {
          const next = voiceSessionSchema.parse(
            await this.options.api.control(
              this.options.conversationId,
              this.session.id,
              {
                command_id: this.randomId(),
                expected_revision: this.session.control_revision,
                action: desiredMute ? "mute" : "unmute",
              },
              this.abort.signal,
            ),
          );
          if (this.closed) return;
          if (next.id !== this.session.id)
            throw localizedError("Voice session changed");
          if (isCurrentVoiceSession(next, this.session)) this.session = next;
          if (this.protocol === "openai_live" && desiredMute && !this.session.muted)
            throw localizedError("Voice state could not be verified. Start a new call.");
        } catch {
          if (this.closed) return;
          if (!desiredMute && this.pendingMute !== undefined) continue;
          this.fail(() =>
            translateApp("Voice controls changed. End this call and start a new call."),
          );
          return;
        }
      }
    } finally {
      this.pendingMute = undefined;
      this.controlPending = false;
      if (!this.closed) this.updateInput();
    }
  }

  async stopTask(id: string) {
    if (this.closed) return;
    try {
      await this.options.api.cancelRequest(
        this.options.conversationId,
        id,
        this.abort.signal,
      );
    } catch {
      if (!this.closed)
        this.publishError(
          () => (translateApp(
            "The task could not be stopped. Try again from the chat.",
          )),
        );
    }
  }

  end(): Promise<void> {
    return this.endCall(true);
  }

  private async observeProviderDisconnect(message: () => string) {
    if (this.mediaDisconnected || !this.session) return;
    this.mediaDisconnected = true;
    this.releaseHeldInput();
    this.applyInput(false);
    const session = this.session;
    const isUserEnd = (value: VoiceSession) =>
      value.end_requested &&
      value.end_reason === "user_ended" &&
      (value.state === "closing" || value.state === "closed");
    try {
      const status = this.options.api.status;
      const next =
        isUserEnd(session) || !status
          ? session
          : voiceSessionSchema.parse(
              await this.startupOperation(
                (signal) =>
                  status(this.options.conversationId, session.id, signal),
                2_000,
              ),
            );
      if (this.closed) return;
      const current = this.session;
      if (
        next.id === current.id &&
        next.generation === current.generation &&
        next.control_revision >= current.control_revision
      ) {
        this.session = next;
      }
    } catch {
      // A newer control snapshot can still verify End while the GET fails.
    }
    if (this.closed) return;
    if (isUserEnd(this.session)) {
      // Preserve a newer control snapshot when the status GET is stale or fails.
      this.closed = true;
      this.endPromise = this.endRemote(this.session, true, false);
      return;
    }
    this.fail(message);
  }

  private endCall(graceful: boolean): Promise<void> {
    if (this.endPromise) return this.endPromise;
    if (this.closed) return Promise.resolve();
    const session = this.session;
    this.outstandingEnd =
      session && !["closed", "failed"].includes(session.state)
        ? session
        : undefined;
    if (!session && this.startInFlight) this.options.onCleanup?.(null, true);
    const drain =
      graceful &&
      !!session &&
      this.protocol === "openai_live" &&
      this.reconnectDeadline === undefined &&
      this.socket?.readyState === 1;
    if (drain) {
      // Lock every input/output path synchronously, keeping only transport
      // alive so NyxID can obtain the provider's final close acknowledgement.
      this.closed = true;
      this.ready = false;
      this.clearReadinessTimeout();
      if (this.heartbeat !== undefined)
        this.clock.clearInterval(this.heartbeat);
      this.heartbeat = undefined;
      this.releaseHeldInput();
      this.applyInput(false);
      this.speakerMuted = true;
      this.options.media.muteSpeaker(true);
      this.options.media.flush();
      this.pendingAudio = undefined;
      this.options.media.beginEndDrain?.();
    } else {
      this.closed = true;
      this.ready = false;
      // Cancel the foreground startup wait. Media has a separate lifetime:
      // its native abort listeners run only after endRemote dispatches End.
      this.abort.abort();
    }
    this.endPromise = session
      ? this.endRemote(session, drain)
      : Promise.resolve();
    // Invoke End while transport/media still exist, including Android and Grok.
    if (!drain) this.dispose();
    return this.endPromise;
  }

  private async endRemote(
    session: VoiceSession,
    drain = false,
    requestEnd = true,
  ) {
    if (this.endingSessions.has(session.id)) return;
    this.endingSessions.add(session.id);
    this.outstandingEnd = session;
    this.options.onCleanup?.(session, false, this.options.conversationId);
    const controller = new AbortController();
    let accepting = true;
    let terminalAccepted = false;
    let complete!: () => void;
    const finished = new Promise<void>((resolve) => {
      complete = resolve;
    });
    const accept = (next: VoiceSession, snapshot?: VoiceSnapshot) => {
      if (!accepting || terminalAccepted) return false;
      const observed = this.outstandingEnd ?? this.session ?? session;
      if (
        next.id !== session.id ||
        next.generation < observed.generation ||
        (next.generation === observed.generation &&
          next.control_revision < observed.control_revision)
      )
        return false;
      const terminal = next.state === "closed" || next.state === "failed";
      this.session = next;
      if (snapshot) this.snapshot = snapshot;
      this.outstandingEnd = terminal ? undefined : next;
      if (terminal) {
        terminalAccepted = true;
        this.options.onSnapshot({
          type: "snapshot",
          ...this.snapshot,
          session: next,
          captions: this.snapshot?.captions ?? [],
          tasks: this.snapshot?.tasks ?? [],
        });
        complete();
      }
      return true;
    };
    let readingStatus = false;
    const readStatus = async () => {
      if (
        !accepting ||
        terminalAccepted ||
        readingStatus ||
        !this.options.api.status
      )
        return;
      readingStatus = true;
      try {
        const next = voiceSessionSchema.parse(
          await this.options.api.status(
            this.options.conversationId,
            session.id,
            controller.signal,
          ),
        );
        accept(next);
      } catch {
        // The control socket or the next bounded read can still confirm End.
      } finally {
        readingStatus = false;
      }
    };
    // The native view/control stream can disappear before its terminal snapshot.
    // Observe the exact call during the drain instead of waiting out seven seconds.
    const statusPoll =
      drain && this.options.api.status
        ? this.clock.setInterval(() => void readStatus(), 500)
        : undefined;
    if (drain)
      this.onDrainSnapshot = (snapshot) => {
        accept(snapshot.session, snapshot);
      };
    // Absolute budget includes the POST itself. Abort is paired with a race so
    // even an adapter that ignores cancellation cannot strand local resources.
    const deadline = this.clock.setTimeout(() => {
      accepting = false;
      controller.abort();
      complete();
    }, 7_000);
    const sendEnd = async () => {
      try {
        const next = voiceSessionSchema.parse(
          await this.options.api.control(
            this.options.conversationId,
            session.id,
            {
              command_id: this.randomId(),
              expected_revision: session.control_revision,
              action: "end",
            },
            controller.signal,
          ),
        );
        accept(next);
        if (drain && !terminalAccepted) void readStatus();
      } catch {
        // Retain the verified identity. A draining control socket can still
        // prove termination after a lost or invalid HTTP response.
      } finally {
        if (!drain) complete();
      }
    };
    if (requestEnd) void sendEnd();
    else accept(session);
    await finished;
    accepting = false;
    this.onDrainSnapshot = undefined;
    this.clock.clearTimeout(deadline);
    if (statusPoll !== undefined) this.clock.clearInterval(statusPoll);
    controller.abort();
    if (drain) this.dispose();
    this.options.onConflict?.(
      this.outstandingEnd ?? null,
      this.outstandingEnd ? this.options.conversationId : undefined,
    );
    this.options.onCleanup?.(
      this.outstandingEnd ?? null,
      false,
      this.options.conversationId,
    );
  }

  private publishError(
    source: () => string,
    recovery?: VoiceStartRecovery,
    kind?: "conflict" | "playback",
  ) {
    this.options.onError(source(), recovery, kind, source);
  }

  private fail(
    message: () => string,
    recovery?: VoiceStartRecovery,
    kind?: "conflict",
  ) {
    if (this.closed) return;
    this.publishError(message, recovery, kind);
    // Device/transport faults require immediate local teardown. A human End
    // preserves quiet transport briefly; a failed transport cannot drain it.
    void this.endCall(false);
  }

  private clearReadinessTimeout() {
    if (this.readinessTimeout !== undefined)
      this.clock.clearTimeout(this.readinessTimeout);
    this.readinessTimeout = undefined;
  }

  private closeControls() {
    if (this.heartbeat !== undefined) this.clock.clearInterval(this.heartbeat);
    this.heartbeat = undefined;
    const socket = this.socket;
    this.socket = undefined;
    if (!socket) return;
    socket.onopen = null;
    socket.onmessage = null;
    socket.onclose = null;
    socket.onerror = null;
    socket.close();
  }

  private dispose() {
    if (this.disposed) return;
    this.disposed = true;
    this.closed = true;
    this.ready = false;
    this.releaseHeldInput();
    this.abort.abort();
    this.mediaAbort.abort();
    this.clearReadinessTimeout();
    this.clearReconnect();
    this.pendingAudio = undefined;
    this.unsubscribe();
    this.applyInput(false);
    this.options.media.close();
    this.closeControls();
    this.options.onClosed?.();
  }
}
