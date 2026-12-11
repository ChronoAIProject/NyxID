import { voiceStartError, type VoiceStartStep } from "./voice-start-error";
import {
  MicrophoneCapture,
  AudioActivityMeter,
  microphoneError,
  type AudioActivity,
  type PreparedMicrophone,
} from "./microphone-capture";
import { GrokAudio } from "./grok-audio";
import { api, apiClient, apiUrl, ApiError } from "./api-client";
import {
  isCurrentVoiceSession,
  openAIControlRetryDelaysMs,
  voiceHeartbeatWindowMs,
} from "../../../shared/openaiVoiceRecovery";
import {
  voiceStartedSchema,
  voiceStartFailureSchema,
  voiceSessionSchema,
  voiceSnapshotSchema,
  activeVoiceSessionSchema,
  type VoicePreferences,
  type VoiceSession,
  type VoiceSnapshot,
} from "@/schemas/assistant-voice";

export type VoiceConnectionStatus =
  | "microphone"
  | "audio"
  | "server"
  | "connecting"
  | "ready"
  | "reconnecting";

const heartbeatIntervalMs = 1_000;

/** Media is ephemeral; only the server's sideband can admit work or usage. */
export class AssistantVoiceClient {
  private grok?: GrokAudio;
  private audioEnd?: number;
  private peer?: RTCPeerConnection;
  private media?: MediaStream;
  private capture?: MicrophoneCapture;
  private meter?: AudioActivityMeter;
  private controlSocket?: WebSocket;
  private audio?: HTMLAudioElement;
  private session?: VoiceSession;
  private abort = new AbortController();
  private heartbeat?: ReturnType<typeof setInterval>;
  private reconnectTimer?: ReturnType<typeof setTimeout>;
  private reconnectTimeout?: ReturnType<typeof setTimeout>;
  private reconnectDeadline?: number;
  private lastHeartbeatAt?: number;
  private reconnectAttempt = 0;
  private started = false;
  private controlsReady = false;
  private closed = false;
  private disposed = false;
  private held = false;
  private controlPending = false;
  private pendingMute?: boolean;
  private connectedOnce = false;
  private speakerMuted = false;
  private connectionStatus?: VoiceConnectionStatus;
  private phaseStartedAt = 0;
  private startupAt?: number;
  get isClosed() {
    return this.closed;
  }
  private revision = 0;
  private preferences?: VoicePreferences;
  private thread: string;
  private onSnapshot: (value: VoiceSnapshot) => void;
  private onError: (message: string) => void;
  private startRequestId?: string;
  private onClosed: () => void;
  private lastPlaybackMs = 0;
  private onActivity: (activity: AudioActivity) => void;
  private onConflict: (session: VoiceSession | null) => void;
  private onStatus: (status: VoiceConnectionStatus) => void;
  private readonly onInputGate: (enabled: boolean) => void;
  constructor(
    thread: string,
    onSnapshot: (value: VoiceSnapshot) => void,
    onError: (message: string) => void,
    onClosed: () => void = () => {},
    onConflict: (session: VoiceSession | null) => void = () => {},
    privateActivity: (activity: AudioActivity) => void = () => {},
    onStatus: (status: VoiceConnectionStatus) => void = () => {},
    onInputGate: (enabled: boolean) => void = () => {},
  ) {
    this.thread = thread;
    this.onSnapshot = onSnapshot;
    this.onError = onError;
    this.onClosed = onClosed;
    this.onConflict = onConflict;
    this.onActivity = privateActivity;
    this.onStatus = onStatus;
    this.onInputGate = onInputGate;
  }
  private setStatus(status: VoiceConnectionStatus) {
    if (this.closed || this.connectionStatus === status) return;
    const now = performance.now();
    if (this.startupAt !== undefined) {
      if (this.connectionStatus) {
        const name = `nyxid.voice.startup.${this.connectionStatus}`;
        performance.clearMeasures(name);
        performance.measure(name, { start: this.phaseStartedAt, end: now });
      }
      if (status === "ready") {
        performance.clearMeasures("nyxid.voice.startup.total");
        performance.measure("nyxid.voice.startup.total", {
          start: this.startupAt,
          end: now,
        });
        this.startupAt = undefined;
      }
    }
    this.phaseStartedAt = now;
    this.connectionStatus = status;
    this.onStatus(status);
  }
  private path() {
    return `/assistant/nyxagent/conversations/${this.thread}/voice-sessions`;
  }
  private preparation?: PreparedMicrophone;
  async start(
    preferences: VoicePreferences,
    protocol: "openai_live" | "xai_realtime" = "openai_live",
    beforeProvider?: () => Promise<void>,
    preparation?: PreparedMicrophone,
    deviceId?: string,
  ) {
    if (this.closed || this.connectionStatus) return;
    this.startupAt = preparation?.startedAt ?? performance.now();
    for (const phase of [
      "preparation",
      "microphone",
      "audio",
      "server",
      "connecting",
      "reconnecting",
      "total",
    ])
      performance.clearMeasures(`nyxid.voice.startup.${phase}`);
    performance.measure("nyxid.voice.startup.preparation", {
      start: this.startupAt,
      end: performance.now(),
    });
    this.setStatus("microphone");
    this.preferences = preferences;
    this.preparation = preparation;
    this.startRequestId = crypto.randomUUID();
    let step: VoiceStartStep = "microphone";
    try {
      this.audio = document.createElement("audio");
      this.audio.autoplay = true;
      this.audio.setAttribute("playsinline", "");
      const revoked = () => {
        this.onError(
          "Microphone access ended. Start a new call when it is available.",
        );
        void this.end();
      };
      if (preparation?.isClosed)
        throw new DOMException("Cancelled", "AbortError");
      this.capture =
        preparation?.capture ?? new MicrophoneCapture(revoked, deviceId);
      const activity = (value: AudioActivity) => {
        const playing = !!this.audio && !this.audio.paused;
        const audible = playing && !this.audio!.muted && this.audio!.volume > 0;
        // Caption progression follows the media timeline, including speaker mute.
        // It is not proof of audible delivery; paused/closed media retain progress.
        if (playing)
          this.lastPlaybackMs = Math.max(this.lastPlaybackMs, value.playbackMs);
        this.onActivity({
          ...value,
          output: audible ? value.output : 0,
          playbackMs: this.lastPlaybackMs,
        });
      };
      const playback = () =>
        this.grok?.watermark() ??
        Math.max(0, Math.floor((this.audio?.currentTime ?? 0) * 1000));
      if (preparation) {
        this.meter = preparation.meter;
        this.meter.playbackFrom(playback);
        preparation.listen(activity, revoked);
      } else this.meter = new AudioActivityMeter(activity, playback);
      const media = await (preparation?.ready ?? this.capture.ready);
      if (this.closed) {
        this.capture?.close();
        return;
      }
      this.media = media;
      if (preparation?.isClosed)
        throw new DOMException("Cancelled", "AbortError");
      if (!preparation) this.meter.watch(media, "input");
      if (beforeProvider) {
        step = "settings";
        await beforeProvider();
      }
      if (this.closed) return;
      media.getAudioTracks().forEach((t) => {
        t.enabled = false;
      });
      step = "webrtc";
      this.setStatus("audio");
      if (protocol === "xai_realtime") {
        if (preferences.input_mode !== "push_to_talk")
          throw new Error("Grok requires Hold to talk");
        this.grok = new GrokAudio(
          this.audio,
          (bytes) => {
            const socket = this.controlSocket;
            if (
              !this.closed &&
              this.held &&
              socket?.readyState === WebSocket.OPEN
            ) {
              if (socket.bufferedAmount > 96000) {
                this.onError(
                  "Voice audio connection is too slow. Please reconnect.",
                );
                void this.end();
              } else socket.send(bytes);
            }
          },
          () => {
            if (!this.closed) {
              this.onError(
                "Voice playback could not be verified. Use headphones and restart the call.",
              );
              void this.end();
            }
          },
          (stream) => this.meter?.watch(stream, "output"),
          this.meter.audioContext,
        );
        await this.grok.start(media);
        if (this.closed) return;
        step = "server";
        this.setStatus("server");
        const raw = await apiClient(this.path(), {
          method: "POST",
          signal: this.abort.signal,
          body: {
            client_request_id: this.startRequestId,
            preferences,
            sdp_offer: "",
          },
        });
        step = "response";
        const result = voiceStartedSchema.parse(raw);
        this.session = result.session;
        if (this.closed) {
          await this.end();
          return;
        }
        this.started = true;
        step = "transport";
        this.openControls();
        return;
      }
      const peer = new RTCPeerConnection();
      this.peer = peer;
      media.getTracks().forEach((t) => peer.addTrack(t, media));
      peer.ontrack = ({ streams, track }) => {
        if (!this.audio || this.closed) return;
        this.audio.srcObject = streams[0] ?? new MediaStream([track]);
        this.meter?.watch(this.audio.srcObject as MediaStream, "output");
        void this.resumeAudio();
      };
      peer.onconnectionstatechange = () => {
        if (this.closed || this.peer !== peer) return;
        if (
          peer.connectionState === "failed" ||
          (peer.connectionState === "closed" && this.reconnectDeadline !== undefined)
        ) {
          this.onError(
            this.connectedOnce
              ? "Voice connection lost. Start a new call to reconnect."
              : "WebRTC negotiation failed",
          );
          void this.end();
          this.dispose();
        }
      };
      const events = peer.createDataChannel("oai-events");
      events.onmessage = ({ data }) => {
        if (this.closed || typeof data !== "string" || data.length > 262144)
          return;
        try {
          const event: unknown = JSON.parse(data);
          if (
            typeof event === "object" &&
            event !== null &&
            "type" in event &&
            event.type === "session.started"
          ) {
            this.started = true;
            this.updateInput();
          }
        } catch {
          /* No provider payload is logged or sent to the backend. */
        }
      };
      await peer.setLocalDescription(await peer.createOffer());
      await this.waitForIce(peer);
      if (this.closed) return;
      step = "server";
      this.setStatus("server");
      const raw = await apiClient(this.path(), {
        method: "POST",
        signal: this.abort.signal,
        body: {
          client_request_id: this.startRequestId,
          preferences,
          sdp_offer: peer.localDescription?.sdp,
        },
      });
      step = "response";
      const result = voiceStartedSchema.parse(raw);
      this.session = result.session;
      if (this.closed) {
        await this.end();
        return;
      }
      step = "webrtc";
      await peer.setRemoteDescription({
        type: "answer",
        sdp: result.sdp_answer,
      });
      step = "transport";
      this.openControls();
    } catch (error) {
      if (!this.closed) {
        if (!this.session && step === "server") {
          try {
            const active = activeVoiceSessionSchema.parse(
              await api.get(`${this.path()}/active`),
            );
            if (
              active.session?.client_request_id &&
              active.session.client_request_id === this.startRequestId
            ) {
              this.session = active.session;
            } else if (
              active.session ||
              (error instanceof ApiError && error.status === 409)
            ) {
              this.onConflict(active.session);
            }
          } catch {
            this.onConflict(null);
          }
        }
        this.onError(
          step === "microphone"
            ? microphoneError(error)
            : voiceStartError(error, step),
        );
      }
      await this.end();
    }
  }

  /** Attach only the browser control stream to a durable server call. */
  rejoin(session: VoiceSession) {
    if (this.closed || !session.resumable) return;
    this.session = session;
    this.started = true;
    this.controlsReady = false;
    this.reconnectAttempt = 0;
    this.openControls();
  }
  private waitForIce(peer: RTCPeerConnection): Promise<void> {
    if (peer.iceGatheringState === "complete") return Promise.resolve();
    return new Promise((resolve, reject) => {
      const finish = (error?: Error) => {
        clearTimeout(timer);
        peer.removeEventListener("icegatheringstatechange", changed);
        this.abort.signal.removeEventListener("abort", aborted);
        if (error) reject(error);
        else resolve();
      };
      const changed = () => {
        if (peer.iceGatheringState === "complete") finish();
      };
      const aborted = () => finish(new Error("Voice ended"));
      const timer = setTimeout(
        () => finish(new Error("ICE gathering timed out")),
        5000,
      );
      peer.addEventListener("icegatheringstatechange", changed);
      this.abort.signal.addEventListener("abort", aborted, { once: true });
      if (this.abort.signal.aborted) aborted();
      else changed();
    });
  }
  private openControls() {
    if (!this.session || this.closed) return;
    if (this.recoveryExpired()) return;
    if (this.connectionStatus !== "reconnecting") this.setStatus("connecting");
    const openedAt = performance.now();
    const openedAtWall = Date.now();
    this.controlsReady = false;
    const url = new URL(
      apiUrl(`${this.path()}/${this.session.id}/stream`),
      window.location.href,
    );
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    const socket = new WebSocket(url);
    this.controlSocket = socket;
    socket.binaryType = "arraybuffer";
    socket.onmessage = ({ data }) => {
      if (this.closed || socket !== this.controlSocket || this.recoveryExpired()) return;
      let event: unknown;
      try {
        if (this.grok && data instanceof ArrayBuffer) {
          if (
            this.audioEnd === undefined ||
            data.byteLength > 1920 ||
            data.byteLength % 2 !== 0
          )
            throw new Error("Invalid PCM frame");
          this.grok.enqueue(data, this.audioEnd);
          this.audioEnd = undefined;
          return;
        }
        event = JSON.parse(String(data));
      } catch {
        this.recoverControlProtocol(socket, disconnected);
        return;
      }
      try {
        const control = event as {
          type?: string;
          generation?: number;
          end_ms?: number;
        };
        if (
          this.grok &&
          (control.type === "audio" || control.type === "audio_flush")
        ) {
          if (control.generation !== this.session?.generation || this.closed)
            return;
          if (control.type === "audio_flush") {
            this.grok.flush();
            this.audioEnd = undefined;
            return;
          }
          if (
            this.audioEnd !== undefined ||
            !Number.isSafeInteger(control.end_ms) ||
            control.end_ms! < 0 ||
            control.end_ms! > 1830000
          )
            throw new Error("Invalid playback watermark");
          this.audioEnd = control.end_ms;
          return;
        }
        if (control.type === "start_failed") {
          const failure = voiceStartFailureSchema.parse(event);
          this.onError(
            voiceStartError(new ApiError(503, failure.error), "server"),
          );
          this.dispose();
          return;
        }
        // New control event types do not invalidate an established call.
        if (control.type !== "snapshot") return;
        const result = voiceSnapshotSchema.safeParse(event);
        if (!result.success) {
          this.recoverControlProtocol(socket, disconnected);
          return;
        }
        const snapshot = result.data;
        const previous = this.session;
        if (!previous || !isCurrentVoiceSession(snapshot.session, previous)) return;
        const active = snapshot.session.state === "active" && !snapshot.session.end_requested;
        const restoring = active && this.reconnectDeadline !== undefined;
        // A snapshot queued on this replacement socket may predate wake on
        // browsers whose monotonic clocks stop during sleep.
        if (
          restoring &&
          Date.now() - openedAtWall - (performance.now() - openedAt) >= heartbeatIntervalMs
        ) {
          disconnected();
          return;
        }
        if (
          snapshot.session.generation !== previous.generation ||
          snapshot.session.muted || snapshot.session.input_muted || !active
        ) this.held = false;
        this.session = snapshot.session;
        if (restoring) {
          if (!this.sendHeartbeat(socket)) {
            disconnected();
            return;
          }
          this.clearReconnect();
        }
        this.controlsReady = true;
        if (active || !this.peer) this.reconnectAttempt = 0;
        this.onSnapshot(snapshot);
        this.updateInput();
        if (
          snapshot.session.state === "closed" ||
          snapshot.session.state === "failed"
        ) {
          if (snapshot.session.end_reason === "server_update")
            this.onError(
              "The call ended during a server update; start a new call",
            );
          else if (this.peer && snapshot.session.end_reason === "client_lost")
            this.onError("Voice connection lost. Start a new call to reconnect.");
          this.dispose();
        }
      } catch {
        this.recoverControlProtocol(socket, disconnected);
      }
    };
    const disconnected = () => {
      if (this.closed || socket !== this.controlSocket) return;
      this.closeControls();
      this.audioEnd = undefined;
      this.grok?.flush();
      this.controlsReady = false;
      this.held = false;
      this.updateInput();
      this.setStatus("reconnecting");
      if (this.peer && this.reconnectDeadline === undefined) {
        this.reconnectDeadline = (this.lastHeartbeatAt ?? openedAt) + voiceHeartbeatWindowMs;
        if (this.recoveryExpired()) return;
        this.reconnectTimeout = setTimeout(
          () => this.failControlRecovery(), this.reconnectDeadline - performance.now(),
        );
      }
      const delays = this.peer ? openAIControlRetryDelaysMs : [1000, 2000, 4000, 8000, 15000, 30000];
      const delay = delays[this.reconnectAttempt++];
      if (delay === undefined) {
        this.failControlRecovery();
        return;
      }
      this.reconnectTimer = setTimeout(() => {
        this.reconnectTimer = undefined;
        if (this.closed || this.recoveryExpired()) return;
        try {
          this.openControls();
        } catch {
          this.failControlRecovery();
        }
      }, delay);
    };
    socket.onclose = disconnected;
    if (this.peer) socket.onerror = disconnected;
    this.heartbeat = setInterval(() => {
      if (this.closed || socket !== this.controlSocket) return;
      if (!this.controlsReady || this.reconnectDeadline !== undefined) return;
      if (socket.readyState !== WebSocket.OPEN && !this.peer) return;
      if (!this.sendHeartbeat(socket)) disconnected();
    }, heartbeatIntervalMs);
  }
  private sendHeartbeat(socket: WebSocket) {
    if (!this.session || socket.readyState !== WebSocket.OPEN) return false;
    try {
      socket.send(JSON.stringify({
        type: "heartbeat",
        generation: this.session.generation,
        revision: ++this.revision,
        playback_ms:
          this.grok?.watermark() ??
          Math.max(0, Math.floor((this.audio?.currentTime ?? 0) * 1000)),
        playback_audible:
          !!this.audio && !this.audio.paused && !this.audio.muted && this.audio.volume > 0,
      }));
    } catch {
      return false;
    }
    this.lastHeartbeatAt = performance.now();
    return true;
  }
  private recoveryExpired() {
    if (this.reconnectDeadline === undefined || performance.now() < this.reconnectDeadline) return false;
    this.failControlRecovery();
    return true;
  }
  private failControlRecovery() {
    if (this.closed) return;
    this.onError(this.peer
      ? "Voice connection lost. Start a new call to reconnect."
      : "Voice control connection could not reconnect.");
    // Server heartbeat expiry owns remote cleanup after transport loss.
    this.dispose();
  }
  private closeControls() {
    clearInterval(this.heartbeat);
    this.heartbeat = undefined;
    const socket = this.controlSocket;
    this.controlSocket = undefined;
    socket?.close();
  }
  private clearReconnect() {
    clearTimeout(this.reconnectTimer);
    clearTimeout(this.reconnectTimeout);
    this.reconnectTimer = this.reconnectTimeout = undefined;
    this.reconnectDeadline = undefined;
  }
  /**
   * A forward-compatible server event must not turn into an implicit hang-up.
   * Drop this control socket and let the existing bounded reconnect path obtain
   * a fresh snapshot while the durable call keeps running on the server.
   */
  private recoverControlProtocol(socket: WebSocket, disconnected: () => void) {
    if (this.closed || socket !== this.controlSocket) return;
    if (this.peer) {
      disconnected();
      return;
    }
    if (this.heartbeat) clearInterval(this.heartbeat);
    this.heartbeat = undefined;
    this.audioEnd = undefined;
    this.grok?.flush();
    this.controlsReady = false;
    this.held = false;
    this.updateInput();
    this.setStatus("reconnecting");
    socket.close();
  }
  private updateInput() {
    const ready =
      !this.closed &&
      this.started &&
      this.controlsReady &&
      this.reconnectDeadline === undefined &&
      this.session?.state === "active" &&
      !this.session.end_requested;
    if (ready) {
      this.connectedOnce = true;
      this.setStatus("ready");
    }
    const enabled =
      ready &&
      !this.session?.muted &&
      !this.session?.input_muted &&
      !this.controlPending &&
      (this.preferences?.input_mode === "automatic" || this.held);
    this.media?.getAudioTracks().forEach((t) => {
      t.enabled = enabled;
    });
    this.grok?.capture(!!enabled);
    this.onInputGate(!!enabled);
  }
  hold(pressed: boolean) {
    if (this.closed || this.held === pressed) return;
    if (
      pressed &&
      (!this.started ||
        !this.controlsReady ||
        this.reconnectDeadline !== undefined ||
        this.session?.state !== "active" ||
        this.session.end_requested ||
        this.controlPending ||
        this.session.muted ||
        this.session.input_muted)
    )
      return;
    if (this.grok) {
      if (this.controlSocket?.readyState === WebSocket.OPEN)
        this.controlSocket.send(
          JSON.stringify({ type: pressed ? "ptt_begin" : "ptt_commit" }),
        );
    }
    this.held = pressed;
    this.updateInput();
  }
  muteSpeaker(muted: boolean) {
    this.speakerMuted = muted;
    if (this.audio) this.audio.muted = muted;
  }
  async resumeAudio() {
    if (this.audio) this.audio.muted = this.speakerMuted;
    try {
      await this.meter?.resume();
      await this.grok?.resume();
      await this.audio?.play();
    } catch {
      this.onError("Tap Resume audio to hear the assistant.");
    }
  }
  async mute(muted: boolean) {
    if (!this.session || this.closed) return;
    // Keep the input gate closed across the in-flight command and any newer intent.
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
            await api.post(`${this.path()}/${this.session.id}/control`, {
              command_id: crypto.randomUUID(),
              expected_revision: this.session.control_revision,
              action: desiredMute ? "mute" : "unmute",
            }),
          );
          if (this.closed || !this.session) return;
          if (next.id !== this.session.id) throw new Error("Voice session changed");
          if (isCurrentVoiceSession(next, this.session)) this.session = next;
          if (desiredMute && !this.session.muted)
            throw new Error("Mute was not confirmed");
        } catch {
          if (this.closed) return;
          if (!desiredMute && this.pendingMute !== undefined) continue;
          this.onError("Voice controls changed. End this call and reconnect.");
          if (desiredMute) {
            void this.end();
            this.dispose();
            return;
          }
        }
      }
    } finally {
      this.pendingMute = undefined;
      this.controlPending = false;
      if (!this.closed) this.updateInput();
    }
  }
  async stopTask(id: string) {
    try {
      await api.post(
        `/assistant/nyxagent/conversations/${this.thread}/voice-requests/${id}/cancel`,
        {},
      );
    } catch {
      this.onError("The task could not be stopped. Try again from the thread.");
    }
  }
  async end() {
    const wasClosed = this.closed;
    const recovering = this.connectionStatus === "reconnecting";
    this.closed = true;
    this.clearReconnect();
    this.onInputGate(false);
    this.abort.abort();
    this.preparation?.close();
    if (!this.preparation) {
      this.capture?.close();
      this.meter?.close();
    }
    if (!wasClosed) this.onClosed();
    this.media?.getTracks().forEach((t) => {
      t.enabled = false;
    });
    this.audio?.pause();
    this.grok?.close();
    const session = this.session;
    this.session = undefined;
    if (!session) {
      this.dispose();
      return;
    }
    if (recovering) this.dispose();
    try {
      await api.post(`${this.path()}/${session.id}/control`, {
        command_id: crypto.randomUUID(),
        expected_revision: session.control_revision,
        action: "end",
      });
    } catch {
      /* Server heartbeat expiry still closes the call. Never retry session creation. */
    } finally {
      if (!this.disposed) setTimeout(() => this.dispose(), 5000);
    }
  }
  private dispose() {
    if (this.disposed) return;
    this.disposed = true;
    const wasClosed = this.closed;
    this.closed = true;
    this.onInputGate(false);
    this.abort.abort();
    this.preparation?.close();
    if (!this.preparation) {
      this.capture?.close();
      this.meter?.close();
    }
    this.clearReconnect();
    this.peer?.close();
    this.grok?.close();
    this.closeControls();
    this.audio?.pause();
    if (this.audio) this.audio.srcObject = null;
    if (!wasClosed) this.onClosed();
  }
}
