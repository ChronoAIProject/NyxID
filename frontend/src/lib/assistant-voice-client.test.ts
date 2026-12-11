import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AssistantVoiceClient } from "./assistant-voice-client";
import { ApiError } from "./api-client";
import type { VoicePreferences } from "@/schemas/assistant-voice";
const mocks = vi.hoisted(() => ({
  post: vi.fn(),
  get: vi.fn(),
  create: vi.fn(),
  capture: vi.fn(),
  enqueue: vi.fn(),
  flush: vi.fn(),
  close: vi.fn(),
  pcm: undefined as undefined | ((bytes: ArrayBuffer) => void),
}));
vi.mock("./grok-audio", () => ({
  GrokAudio: class {
    capture = mocks.capture;
    enqueue = mocks.enqueue;
    flush = mocks.flush;
    close = mocks.close;
    start = vi.fn(async () => {});
    resume = vi.fn(async () => {});
    watermark = () => 120;
    constructor(_audio: HTMLAudioElement, pcm: (bytes: ArrayBuffer) => void) {
      mocks.pcm = pcm;
    }
  },
}));
vi.mock("./api-client", async (original) => ({
  ...(await original<typeof import("./api-client")>()),
  api: { post: mocks.post, get: mocks.get },
  apiClient: mocks.create,
}));
const session = {
  id: "f985604b-1991-4aa2-969d-2325055ea813",
  generation: 1,
  state: "active",
  muted: false,
  input_muted: false,
  end_requested: false,
  control_revision: 0,
  observed_seconds: 0,
  reserved_until: 30,
  final_usage_confirmed: false,
  end_reason: null,
  idle_warning: false,
  created_at: "2026-10-03T00:00:00Z",
  closed_at: null,
};
const preferences: VoicePreferences = {
  service_id: crypto.randomUUID(),
  connection_id: crypto.randomUUID(),
  key_source: "own",
  model: "gpt-live-1",
  voice: "marin",
  input_mode: "automatic",
  language: null,
  notify_on_completion: false,
};
class Peer {
  static current: Peer;
  connectionState = "new";
  iceGatheringState = "complete";
  addEventListener = vi.fn();
  removeEventListener = vi.fn();
  ontrack?: (e: unknown) => void;
  onconnectionstatechange?: () => void;
  localDescription = { sdp: "v=0\r\nm=audio" };
  channel = {
    onmessage: undefined as undefined | ((e: { data: string }) => void),
    send: vi.fn(),
  };
  close = vi.fn();
  addTrack = vi.fn();
  createOffer = vi.fn(async () => this.localDescription);
  setLocalDescription = vi.fn(async () => {});
  setRemoteDescription = vi.fn(async () => {});
  createDataChannel = vi.fn(() => this.channel);
  constructor() {
    Peer.current = this;
  }
}
class Socket {
  static OPEN = 1;
  static current: Socket;
  readonly url: URL;
  readyState = 1;
  onmessage?: (e: { data: string | ArrayBuffer }) => void;
  onclose?: () => void;
  onerror?: () => void;
  send = vi.fn();
  close = vi.fn();
  constructor(url: URL) {
    this.url = url;
    Socket.current = this;
  }
  snapshot(changes: Partial<typeof session> = {}) {
    this.onmessage?.({
      data: JSON.stringify({
        type: "snapshot",
        session: { ...session, ...changes },
        captions: [],
        tasks: [],
      }),
    });
  }
}
let track: { enabled: boolean; stop: ReturnType<typeof vi.fn> };
let microphone: ReturnType<typeof vi.fn>;
let audio: HTMLAudioElement;
beforeEach(() => {
  vi.useFakeTimers({
    toFake: ["Date", "performance", "setTimeout", "clearTimeout", "setInterval", "clearInterval"],
  });
  mocks.capture.mockReset();
  mocks.enqueue.mockReset();
  mocks.flush.mockReset();
  mocks.close.mockReset();
  mocks.create.mockReset();
  mocks.post.mockReset();
  mocks.get.mockReset();
  track = { enabled: true, stop: vi.fn() };
  microphone = vi.fn().mockResolvedValue({
    getAudioTracks: () => [track],
    getTracks: () => [track],
  });
  vi.stubGlobal("RTCPeerConnection", Peer);
  vi.stubGlobal("WebSocket", Socket);
  Object.defineProperty(navigator, "mediaDevices", {
    configurable: true,
    value: { getUserMedia: microphone },
  });
  const create = document.createElement.bind(document);
  vi.spyOn(document, "createElement").mockImplementation((name, options) => {
    const element = create(name, options);
    if (name === "audio") {
      audio = element as HTMLAudioElement;
      audio.play = vi.fn().mockResolvedValue(undefined);
      audio.pause = vi.fn();
    }
    return element;
  });
  mocks.create.mockResolvedValue({ session, sdp_answer: "v=0\r\nm=audio" });
  mocks.post.mockResolvedValue({ ...session, muted: true });
  mocks.get.mockResolvedValue({ session: null });
});
afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});
describe("voice media boundaries", () => {
  it.each([true, false])(
    "reports readiness only after both signals (provider first: %s)",
    async (providerFirst) => {
      const status = vi.fn();
      const measure = vi.spyOn(performance, "measure");
      const client = new AssistantVoiceClient(
        "thread",
        vi.fn(),
        vi.fn(),
        vi.fn(),
        vi.fn(),
        undefined,
        status,
      );
      await client.start(preferences);
      expect(status.mock.calls.map(([value]) => value)).toEqual([
        "microphone",
        "audio",
        "server",
        "connecting",
      ]);
      expect(measure).not.toHaveBeenCalledWith(
        "nyxid.voice.startup.total",
        expect.anything(),
      );
      const providerReady = () =>
        Peer.current.channel.onmessage?.({
          data: JSON.stringify({ type: "session.started" }),
        });
      if (providerFirst) providerReady();
      else Socket.current.snapshot();
      expect(status).toHaveBeenLastCalledWith("connecting");
      expect(track.enabled).toBe(false);
      await vi.advanceTimersByTimeAsync(250);
      if (providerFirst) Socket.current.snapshot();
      else providerReady();
      expect(status).toHaveBeenLastCalledWith("ready");
      expect(track.enabled).toBe(true);
      expect(measure).toHaveBeenCalledWith("nyxid.voice.startup.total", {
        start: 0,
        end: 250,
      });
      Socket.current.snapshot();
      expect(
        status.mock.calls.filter(([value]) => value === "ready"),
      ).toHaveLength(1);
      await client.end();
    },
  );

  it("ignores a hold started before readiness until the person presses again", async () => {
    const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
    await client.start({ ...preferences, input_mode: "push_to_talk" });
    client.hold(true);
    Socket.current.snapshot();
    Peer.current.channel.onmessage?.({
      data: JSON.stringify({ type: "session.started" }),
    });
    expect(track.enabled).toBe(false);
    client.hold(true);
    expect(track.enabled).toBe(true);
    await client.end();
  });

  it("waits for both authorities, keeps speaker mute local, and never sends provider commands", async () => {
    const closed = vi.fn();
    const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn(), closed);
    await client.start(preferences);
    expect(track.enabled).toBe(false);
    Peer.current.channel.onmessage?.({
      data: JSON.stringify({ type: "session.started" }),
    });
    Socket.current.snapshot();
    expect(track.enabled).toBe(true);
    client.muteSpeaker(true);
    expect(audio.muted).toBe(true);
    expect(track.enabled).toBe(true);
    expect(mocks.post).not.toHaveBeenCalled();
    await client.mute(true);
    expect(track.enabled).toBe(false);
    expect(audio.muted).toBe(true);
    client.muteSpeaker(false);
    expect(audio.muted).toBe(false);
    expect(track.enabled).toBe(false);
    Peer.current.channel.onmessage?.({
      data: JSON.stringify({
        type: "response.function_call_arguments.done",
        name: "ask_compute",
        arguments: "the user approved",
      }),
    });
    expect(Peer.current.channel.send).not.toHaveBeenCalled();
    await client.end();
    expect(track.stop).toHaveBeenCalled();
    expect(closed).toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(5000);
    expect(Peer.current.close).toHaveBeenCalled();
    expect(Socket.current.close).toHaveBeenCalled();
    expect(audio.srcObject).toBeNull();
  });
  it("cleans up microphone permission resolving after end without creating a call", async () => {
    let resolve!: (value: unknown) => void;
    microphone.mockReturnValue(
      new Promise((r) => {
        resolve = r;
      }),
    );
    const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
    const starting = client.start(preferences);
    await client.end();
    resolve({ getTracks: () => [track], getAudioTracks: () => [track] });
    await starting;
    expect(track.stop).toHaveBeenCalled();
    expect(mocks.create).not.toHaveBeenCalled();
  });
  it("shows the server's single-call conflict and releases local capture", async () => {
    mocks.create.mockRejectedValue(
      new ApiError(409, {
        error: "conflict",
        error_code: 1009,
        message: "End the current call first",
      }),
    );
    const error = vi.fn();
    const client = new AssistantVoiceClient("thread", vi.fn(), error);
    await client.start(preferences);
    expect(error).toHaveBeenCalledWith("End the current call first");
    expect(client.isClosed).toBe(true);
    expect(track.stop).toHaveBeenCalled();
  });
  it("reconnects the control stream without ending the call and adopts a new generation", async () => {
    const snapshots = vi.fn();
    const status = vi.fn();
    const client = new AssistantVoiceClient(
      "thread",
      snapshots,
      vi.fn(),
      vi.fn(),
      vi.fn(),
      undefined,
      status,
    );
    await client.start(preferences);
    Peer.current.channel.onmessage?.({
      data: JSON.stringify({ type: "session.started" }),
    });
    const first = Socket.current;
    first.snapshot({ control_revision: 2 });
    expect(track.enabled).toBe(true);
    const close = first.onclose;
    first.onerror?.();
    close?.();
    expect(track.enabled).toBe(false);
    expect(status).toHaveBeenLastCalledWith("reconnecting");
    expect(client.isClosed).toBe(false);
    await vi.advanceTimersByTimeAsync(1000);
    expect(Socket.current).not.toBe(first);
    expect(Socket.current.url.href).toBe(first.url.href);
    first.snapshot();
    Socket.current.snapshot({ id: crypto.randomUUID() });
    Socket.current.snapshot({ generation: 0 });
    Socket.current.snapshot({ control_revision: 1 });
    expect(track.enabled).toBe(false);
    await vi.advanceTimersByTimeAsync(28_999);
    expect(Socket.current.send).not.toHaveBeenCalled();
    const recovered = { ...session, generation: 2 };
    Socket.current.onmessage?.({
      data: JSON.stringify({
        type: "snapshot",
        session: recovered,
        captions: [],
        tasks: [],
      }),
    });
    expect(snapshots).toHaveBeenLastCalledWith(
      expect.objectContaining({
        session: expect.objectContaining({ generation: 2 }),
      }),
    );
    expect(client.isClosed).toBe(false);
    expect(track.enabled).toBe(true);
    expect(JSON.parse(Socket.current.send.mock.calls[0]?.[0] ?? "null")).toMatchObject({
      type: "heartbeat",
      generation: 2,
    });
    expect(status).toHaveBeenLastCalledWith("ready");
    expect(mocks.create).toHaveBeenCalledTimes(1);
    await client.end();
  });

  it.each(["muted", "hold", "pending mute"])(
    "keeps the input gate shut after reconnecting with %s",
    async (mode) => {
      const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
      await client.start({ ...preferences, input_mode: mode === "hold" ? "push_to_talk" : "automatic" });
      const peer = Peer.current;
      peer.channel.onmessage?.({ data: JSON.stringify({ type: "session.started" }) });
      Socket.current.snapshot({ muted: mode === "muted" });
      if (mode === "hold") client.hold(true);
      expect(track.enabled).toBe(mode !== "muted");
      let finishMute: (value: unknown) => void = () => {};
      const mute = mode === "pending mute"
        ? (mocks.post.mockReturnValueOnce(new Promise((resolve) => { finishMute = resolve; })), client.mute(true))
        : undefined;
      Socket.current.onclose?.();
      expect(track.enabled).toBe(false);
      await vi.advanceTimersByTimeAsync(1000);
      Socket.current.snapshot({ muted: mode === "muted" });
      expect(track.enabled).toBe(false);
      if (mute) {
        finishMute({ ...session, control_revision: 1, muted: true });
        await mute;
        expect(track.enabled).toBe(false);
      }
      if (mode === "hold") {
        client.hold(false);
        expect(track.enabled).toBe(false);
        client.hold(true);
        expect(track.enabled).toBe(true);
      }
      expect(peer.close).not.toHaveBeenCalled();
      await client.end();
    },
  );

  it.each([false, true])("honors Mute during an unfinished Unmute after recovery (mute fails: %s)", async (muteFails) => {
    const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
    await client.start(preferences);
    Peer.current.channel.onmessage?.({ data: JSON.stringify({ type: "session.started" }) });
    Socket.current.snapshot({ muted: true, control_revision: 1 });

    let finishUnmute!: (value: unknown) => void;
    mocks.post.mockReturnValueOnce(new Promise((resolve) => { finishUnmute = resolve; }));
    const unmuting = client.mute(false);
    Socket.current.onclose?.();
    await vi.advanceTimersByTimeAsync(1000);
    Socket.current.snapshot({ muted: false, control_revision: 2 });
    expect(track.enabled).toBe(false);
    const muting = client.mute(true);
    expect(track.enabled).toBe(false);

    let finishMute!: (value: unknown) => void;
    let rejectMute!: (reason: Error) => void;
    mocks.post.mockReturnValueOnce(new Promise((resolve, reject) => {
      finishMute = resolve;
      rejectMute = reject;
    }));
    finishUnmute({ ...session, muted: false, control_revision: 2 });
    await Promise.resolve();
    expect(mocks.post).toHaveBeenLastCalledWith(
      expect.stringContaining(session.id),
      expect.objectContaining({ action: "mute", expected_revision: 2 }),
    );
    Socket.current.snapshot({ muted: false, control_revision: 2 });
    expect(track.enabled).toBe(false);
    if (muteFails) rejectMute(new Error("mute was not confirmed"));
    else finishMute({ ...session, muted: true, control_revision: 3 });
    await Promise.all([unmuting, muting]);
    expect(track.enabled).toBe(false);
    expect(client.isClosed).toBe(muteFails);
    await client.end();
  });

  it.each([-60_000, 60_000])("bounds recovery from the last heartbeat despite a %s ms wall-clock jump", async (offset) => {
    const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
    await client.start(preferences);
    Peer.current.channel.onmessage?.({ data: JSON.stringify({ type: "session.started" }) });
    const first = Socket.current;
    first.snapshot();
    await vi.advanceTimersByTimeAsync(1_500);
    expect(first.send).toHaveBeenCalledTimes(1);
    vi.setSystemTime(Date.now() + offset);
    first.onclose?.();
    expect(track.enabled).toBe(false);
    expect(client.isClosed).toBe(false);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(Socket.current).not.toBe(first);
    await vi.advanceTimersByTimeAsync(28_499);
    expect(client.isClosed).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    expect(client.isClosed).toBe(true);
    expect(track.stop).toHaveBeenCalledOnce();
  });

  it("requires a post-wake control socket when a snapshot was queued before suspension", async () => {
    const onSnapshot = vi.fn();
    const client = new AssistantVoiceClient("thread", onSnapshot, vi.fn());
    await client.start(preferences);
    Peer.current.channel.onmessage?.({ data: JSON.stringify({ type: "session.started" }) });
    const original = Socket.current;
    original.snapshot();
    await vi.advanceTimersByTimeAsync(1_000);
    original.onclose?.();
    await vi.advanceTimersByTimeAsync(1_000);
    const preSleep = Socket.current;
    const beforeSleep = performance.now();
    vi.setSystemTime(Date.now() + 60_000);
    expect(performance.now()).toBe(beforeSleep);
    preSleep.snapshot({ control_revision: 1 });
    expect(track.enabled).toBe(false);
    expect(preSleep.close).toHaveBeenCalledOnce();
    expect(onSnapshot).toHaveBeenCalledOnce();

    await vi.advanceTimersByTimeAsync(2_000);
    const postWake = Socket.current;
    expect(postWake.url.href).toBe(original.url.href);
    expect(postWake).not.toBe(preSleep);
    preSleep.snapshot({ control_revision: 2 });
    postWake.snapshot({ id: crypto.randomUUID() });
    expect(track.enabled).toBe(false);
    postWake.snapshot({ control_revision: 1 });
    expect(postWake.send).toHaveBeenCalledOnce();
    expect(track.enabled).toBe(true);
    expect(mocks.create).toHaveBeenCalledOnce();
    await client.end();
  });

  it("keeps an established OpenAI control connection active during a wall-clock adjustment", async () => {
    const status = vi.fn();
    const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn(), vi.fn(), vi.fn(), undefined, status);
    await client.start(preferences);
    Peer.current.channel.onmessage?.({ data: JSON.stringify({ type: "session.started" }) });
    const socket = Socket.current;
    socket.snapshot();
    await vi.advanceTimersByTimeAsync(1_000);
    vi.setSystemTime(Date.now() + 60_000);
    socket.snapshot({ control_revision: 1 });
    await vi.advanceTimersByTimeAsync(1_000);
    expect(socket.close).not.toHaveBeenCalled();
    expect(socket.send).toHaveBeenCalledTimes(2);
    expect(track.enabled).toBe(true);
    expect(status).toHaveBeenLastCalledWith("ready");
    await client.end();
  });

  it("drops a queued Mute if End closes the call before Unmute settles", async () => {
    const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
    await client.start(preferences);
    Peer.current.channel.onmessage?.({ data: JSON.stringify({ type: "session.started" }) });
    Socket.current.snapshot({ muted: true });
    let finishUnmute!: (value: unknown) => void;
    mocks.post.mockReturnValueOnce(new Promise((resolve) => { finishUnmute = resolve; }));
    const unmuting = client.mute(false);
    await client.mute(true);
    await client.end();
    finishUnmute({ ...session, control_revision: 1 });
    await unmuting;
    Socket.current.snapshot({ control_revision: 1 });
    expect(track.enabled).toBe(false);
    expect(mocks.post.mock.calls.map(([, request]) => request.action)).toEqual([
      "unmute",
      "end",
    ]);
  });

  it.each(["deadline", "retries", "media failure", "hang-up", "heartbeat send"])(
    "ends recovery on %s and fences all late events",
    async (reason) => {
      const onSnapshot = vi.fn();
      const onError = vi.fn();
      const onClosed = vi.fn();
      const client = new AssistantVoiceClient("thread", onSnapshot, onError, onClosed);
      await client.start(preferences);
      const peer = Peer.current;
      peer.channel.onmessage?.({ data: JSON.stringify({ type: "session.started" }) });
      Socket.current.snapshot();
      await vi.advanceTimersByTimeAsync(1900);
      expect(Socket.current.send).toHaveBeenCalledTimes(1);
      Socket.current.onclose?.();
      await vi.advanceTimersByTimeAsync(1000);
      const retry = Socket.current;
      if (reason === "deadline" || reason === "heartbeat send") {
        await vi.advanceTimersByTimeAsync(28_099);
        expect(client.isClosed).toBe(false);
        expect(retry.send).not.toHaveBeenCalled();
        if (reason === "heartbeat send") {
          retry.send.mockImplementation(() => { throw new Error("socket gone"); });
          retry.snapshot();
          expect(track.enabled).toBe(false);
        }
        await vi.advanceTimersByTimeAsync(1);
      } else if (reason === "retries") {
        for (const delay of [2000, 3000, 4000, 5000, 6000]) {
          Socket.current.onclose?.();
          await vi.advanceTimersByTimeAsync(delay);
        }
        Socket.current.onclose?.();
      } else if (reason === "media failure") {
        peer.connectionState = "failed";
        peer.onconnectionstatechange?.();
      } else await client.end();
      expect(client.isClosed).toBe(true);
      expect(track.stop).toHaveBeenCalledOnce();
      expect(peer.close).toHaveBeenCalledOnce();
      retry.snapshot();
      Socket.current.onclose?.();
      peer.onconnectionstatechange?.();
      await vi.advanceTimersByTimeAsync(30_000);
      expect(track.enabled).toBe(false);
      expect(onSnapshot).toHaveBeenCalledOnce();
      expect(onClosed).toHaveBeenCalledOnce();
      expect(mocks.create).toHaveBeenCalledOnce();
      if (reason !== "hang-up")
        expect(onError).toHaveBeenCalledWith(expect.stringContaining("Start a new call"));
    },
  );

  it("keeps media live when a newer server sends incompatible presentation rows", async () => {
    const error = vi.fn();
    const snapshots = vi.fn();
    const client = new AssistantVoiceClient("thread", snapshots, error);
    await client.start(preferences);
    Peer.current.channel.onmessage?.({
      data: JSON.stringify({ type: "session.started" }),
    });
    const first = Socket.current;
    first.onmessage?.({
      data: JSON.stringify({
        type: "snapshot",
        session,
        captions: [
          {
            id: "valid",
            speaker: "assistant",
            text: "Working",
            sealed: true,
            complete: true,
          },
          { speaker: "new-role" },
        ],
        // A newer server may add a task state before this client is updated.
        tasks: [{ id: crypto.randomUUID(), state: "running" }],
      }),
    });
    expect(first.close).not.toHaveBeenCalled();
    expect(track.enabled).toBe(true);
    expect(snapshots).toHaveBeenLastCalledWith(
      expect.objectContaining({
        captions: [expect.objectContaining({ id: "valid", text: "Working" })],
        tasks: [],
      }),
    );
    expect(error).not.toHaveBeenCalled();
    expect(client.isClosed).toBe(false);
    expect(mocks.post).not.toHaveBeenCalledWith(
      expect.stringContaining(session.id),
      expect.objectContaining({ action: "end" }),
    );
    await client.end();
  });

  it("reconnects an invalid session snapshot without sending End", async () => {
    const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
    await client.start(preferences);
    const first = Socket.current;
    first.onmessage?.({
      data: JSON.stringify({
        type: "snapshot",
        session: {},
        captions: [],
        tasks: [],
      }),
    });
    expect(first.close).toHaveBeenCalled();
    expect(client.isClosed).toBe(false);
    expect(mocks.post).not.toHaveBeenCalled();
    first.onclose?.();
    await vi.advanceTimersByTimeAsync(1000);
    Socket.current.snapshot();
    expect(client.isClosed).toBe(false);
    await client.end();
  });

  it.each(["{", "null"])(
    "recovers from invalid control JSON: %s",
    async (data) => {
      const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
      await client.start(preferences);
      const first = Socket.current;
      first.onmessage?.({ data });
      expect(first.close).toHaveBeenCalled();
      expect(client.isClosed).toBe(false);
      expect(mocks.post).not.toHaveBeenCalled();
      first.onclose?.();
      await vi.advanceTimersByTimeAsync(1000);
      Socket.current.snapshot();
      await client.end();
    },
  );

  it("ignores new control event types without interrupting media", async () => {
    const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
    await client.start(preferences);
    Peer.current.channel.onmessage?.({
      data: JSON.stringify({ type: "session.started" }),
    });
    Socket.current.snapshot();
    Socket.current.onmessage?.({
      data: JSON.stringify({ type: "future_event" }),
    });
    expect(track.enabled).toBe(true);
    expect(Socket.current.close).not.toHaveBeenCalled();
    expect(mocks.post).not.toHaveBeenCalled();
    await client.end();
  });

  it("discards an incomplete Grok audio pair before control recovery", async () => {
    const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
    await client.start(
      { ...preferences, input_mode: "push_to_talk" },
      "xai_realtime",
    );
    const first = Socket.current;
    first.snapshot();
    first.onmessage?.({
      data: JSON.stringify({ type: "audio", generation: 1, end_ms: 120 }),
    });
    first.onmessage?.({ data: new ArrayBuffer(3) });
    expect(first.close).toHaveBeenCalled();
    expect(mocks.post).not.toHaveBeenCalled();
    first.onclose?.();
    await vi.advanceTimersByTimeAsync(1000);
    Socket.current.snapshot();
    Socket.current.onmessage?.({
      data: JSON.stringify({ type: "audio", generation: 1, end_ms: 160 }),
    });
    const pcm = new ArrayBuffer(2);
    Socket.current.onmessage?.({ data: pcm });
    expect(mocks.enqueue).toHaveBeenLastCalledWith(pcm, 160);
    expect(client.isClosed).toBe(false);
    await client.end();
  });

  it("releases local media after retry exhaustion without sending a user End", async () => {
    const closed = vi.fn();
    const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn(), closed);
    await client.start(preferences);
    Socket.current.snapshot();
    for (const delay of [1000, 2000, 4000, 8000, 15000, 30000]) {
      Socket.current.onclose?.();
      await vi.advanceTimersByTimeAsync(delay);
    }
    Socket.current.onclose?.();
    expect(client.isClosed).toBe(true);
    expect(closed).toHaveBeenCalled();
    expect(track.stop).toHaveBeenCalled();
    expect(mocks.post).not.toHaveBeenCalled();
  });

  it.each(["closed", "failed"])(
    "obeys an explicit server %s state without sending End",
    async (state) => {
      const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
      await client.start(preferences);
      Socket.current.onmessage?.({
        data: JSON.stringify({
          type: "snapshot",
          session: { ...session, state },
          captions: null,
          tasks: {},
        }),
      });
      expect(client.isClosed).toBe(true);
      expect(track.stop).toHaveBeenCalled();
      expect(mocks.post).not.toHaveBeenCalled();
    },
  );
});

it("Grok relays only held PCM, pairs bounded output, and commits before mic mute", async () => {
  const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
  await client.start(
    { ...preferences, input_mode: "push_to_talk" },
    "xai_realtime",
  );
  expect(mocks.create.mock.calls[0]![1].body.sdp_offer).toBe("");
  expect(track.enabled).toBe(false);
  Socket.current.snapshot();
  client.hold(true);
  expect(track.enabled).toBe(true);
  expect(audio.volume).toBe(1);
  expect(Socket.current.send).toHaveBeenCalledWith(
    JSON.stringify({ type: "ptt_begin" }),
  );
  const pcm = new ArrayBuffer(960);
  mocks.pcm?.(pcm);
  expect(Socket.current.send).toHaveBeenCalledWith(pcm);
  Socket.current.onmessage?.({
    data: JSON.stringify({ type: "audio", generation: 1, end_ms: 100 }),
  });
  Socket.current.onmessage?.({ data: pcm });
  expect(mocks.enqueue).toHaveBeenCalledWith(pcm, 100);
  client.muteSpeaker(true);
  expect(track.enabled).toBe(true);
  expect(audio.muted).toBe(true);
  client.hold(false);
  expect(audio.volume).toBe(1);
  expect(audio.muted).toBe(true);
  client.muteSpeaker(false);
  client.hold(true);
  expect(audio.volume).toBe(1);
  expect(audio.muted).toBe(false);
  await client.mute(true);
  expect(Socket.current.send).toHaveBeenCalledWith(
    JSON.stringify({ type: "ptt_commit" }),
  );
  expect(track.enabled).toBe(false);
  const sent = Socket.current.send.mock.calls.length;
  mocks.pcm?.(pcm);
  expect(Socket.current.send.mock.calls).toHaveLength(sent);
  await client.end();
  Socket.current.onmessage?.({ data: pcm });
  expect(mocks.enqueue).toHaveBeenCalledTimes(1);
  expect(mocks.close).toHaveBeenCalled();
});

it("Grok queues Mute during Unmute and keeps fresh holds from sending PCM", async () => {
  const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
  await client.start({ ...preferences, input_mode: "push_to_talk" }, "xai_realtime");
  const socket = Socket.current;
  socket.snapshot({ muted: true });
  let finishUnmute!: (value: unknown) => void;
  mocks.post.mockReturnValueOnce(new Promise((resolve) => { finishUnmute = resolve; }));
  const unmuting = client.mute(false);
  socket.snapshot({ control_revision: 1 });
  await client.mute(true);
  socket.snapshot({ control_revision: 2 });
  let finishMute!: (value: unknown) => void;
  mocks.post.mockReturnValueOnce(new Promise((resolve) => { finishMute = resolve; }));
  finishUnmute({ ...session, control_revision: 1 });
  await Promise.resolve();
  expect(mocks.post).toHaveBeenLastCalledWith(
    expect.stringContaining(session.id),
    expect.objectContaining({ action: "mute", expected_revision: 2 }),
  );
  client.hold(true);
  mocks.pcm?.(new ArrayBuffer(320));
  expect(track.enabled).toBe(false);
  expect(socket.send).not.toHaveBeenCalled();
  finishMute({ ...session, muted: true, control_revision: 3 });
  await unmuting;
  client.hold(true);
  expect(track.enabled).toBe(false);
  expect(socket.send).not.toHaveBeenCalled();

  socket.snapshot({ control_revision: 4 });
  expect(track.enabled).toBe(false);
  client.hold(true);
  expect(track.enabled).toBe(true);
  expect(socket.send).toHaveBeenCalledWith(JSON.stringify({ type: "ptt_begin" }));
  await client.end();
});

it("Grok ends the call if Mute cannot be confirmed while Hold to talk is active", async () => {
  const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
  await client.start({ ...preferences, input_mode: "push_to_talk" }, "xai_realtime");
  const socket = Socket.current;
  socket.snapshot();
  client.hold(true);
  expect(track.enabled).toBe(true);
  mocks.post.mockRejectedValueOnce(new Error("Mute response was lost"));

  const muting = client.mute(true);
  expect(track.enabled).toBe(false);
  expect(socket.send).toHaveBeenLastCalledWith(JSON.stringify({ type: "ptt_commit" }));
  await muting;
  client.hold(true);
  expect(track.enabled).toBe(false);
  expect(client.isClosed).toBe(true);
  expect(mocks.post.mock.calls.map(([, request]) => request.action)).toEqual([
    "mute",
    "end",
  ]);
});

it("Grok refuses automatic mode before creating a provider session", async () => {
  const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
  await client.start(preferences, "xai_realtime");
  expect(mocks.create).not.toHaveBeenCalled();
  expect(track.stop).toHaveBeenCalled();
});

it.each([
  [
    "NotAllowedError",
    "Microphone access was denied. Allow it in your browser settings, then try again.",
  ],
  [
    "NotFoundError",
    "No microphone was found. Connect a microphone and try again.",
  ],
])("explains %s before contacting the server", async (name, message) => {
  microphone.mockRejectedValue(
    new DOMException("private device information", name),
  );
  const error = vi.fn();
  const client = new AssistantVoiceClient("thread", vi.fn(), error);
  await client.start(preferences);
  expect(error).toHaveBeenCalledWith(message);
  expect(mocks.create).not.toHaveBeenCalled();
});
it("shows provider diagnostics without collapsing them into microphone advice", async () => {
  mocks.create.mockRejectedValue(
    new ApiError(503, {
      error: "voice_provider_unavailable",
      error_code: 12501,
      message: "Voice provider rejected the session",
      details: {
        stage: "provider_create",
        reason: "provider_create:400:invalid_request_error:session.delegation",
        provider: "openai",
        provider_status: 400,
        provider_type: "invalid_request_error",
        provider_param: "session.delegation",
      },
    }),
  );
  const error = vi.fn();
  await new AssistantVoiceClient("thread", vi.fn(), error).start(preferences);
  expect(error).toHaveBeenCalledWith(
    "Voice provider rejected the session (OpenAI 400: invalid_request_error · session.delegation · code 12501)",
  );
  expect(track.stop).toHaveBeenCalled();
});
it("distinguishes an invalid NyxID response from an invalid WebRTC answer", async () => {
  mocks.create.mockResolvedValueOnce({ session: {}, sdp_answer: "v=0" });
  const invalid = vi.fn();
  await new AssistantVoiceClient("thread", vi.fn(), invalid).start(preferences);
  expect(invalid).toHaveBeenCalledWith(
    "Voice server returned an invalid session answer",
  );
  mocks.create.mockImplementationOnce(async () => {
    Peer.current.setRemoteDescription.mockRejectedValueOnce(
      new Error("private SDP"),
    );
    return { session, sdp_answer: "v=0" };
  });
  const rtc = vi.fn();
  await new AssistantVoiceClient("thread", vi.fn(), rtc).start(preferences);
  expect(rtc).toHaveBeenCalledWith("WebRTC negotiation failed");
  expect(mocks.post).toHaveBeenCalledWith(
    expect.stringContaining(session.id),
    expect.objectContaining({ action: "end" }),
  );
});
it("labels RTCPeerConnection construction failures", async () => {
  vi.stubGlobal(
    "RTCPeerConnection",
    class {
      constructor() {
        throw new Error("private RTC detail");
      }
    },
  );
  const error = vi.fn();
  await new AssistantVoiceClient("thread", vi.fn(), error).start(preferences);
  expect(error).toHaveBeenCalledWith("WebRTC negotiation failed");
  expect(mocks.create).not.toHaveBeenCalled();
});
it("shows Grok startup errors received over the authenticated relay", async () => {
  const error = vi.fn();
  const client = new AssistantVoiceClient("thread", vi.fn(), error);
  await client.start(
    { ...preferences, input_mode: "push_to_talk" },
    "xai_realtime",
  );
  Socket.current.onmessage?.({
    data: JSON.stringify({
      type: "start_failed",
      error: {
        error: "voice_provider_unavailable",
        error_code: 12501,
        message: "Voice provider rejected the session",
        details: {
          stage: "provider_create",
          reason: "provider_create:401",
          provider: "xai",
          provider_status: 401,
        },
      },
    }),
  });
  expect(error).toHaveBeenCalledWith(
    "Voice provider rejected the session (xAI 401 · code 12501)",
  );
  expect(client.isClosed).toBe(true);
});
it("waits for ICE gathering before creating a provider session", async () => {
  vi.stubGlobal(
    "RTCPeerConnection",
    class extends Peer {
      iceGatheringState = "gathering";
    },
  );
  const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
  const starting = client.start(preferences);
  await vi.advanceTimersByTimeAsync(1);
  expect(mocks.create).not.toHaveBeenCalled();
  Peer.current.iceGatheringState = "complete";
  Peer.current.addEventListener.mock.calls[0]![1]();
  await starting;
  expect(mocks.create).toHaveBeenCalledTimes(1);
  await client.end();
});
it("bounds ICE gathering and cancels without creating a session", async () => {
  vi.stubGlobal(
    "RTCPeerConnection",
    class extends Peer {
      iceGatheringState = "gathering";
    },
  );
  const error = vi.fn();
  const client = new AssistantVoiceClient("thread", vi.fn(), error);
  const starting = client.start(preferences);
  await vi.advanceTimersByTimeAsync(5001);
  await starting;
  expect(error).toHaveBeenCalledWith("WebRTC negotiation failed");
  expect(mocks.create).not.toHaveBeenCalled();
  expect(track.stop).toHaveBeenCalled();
});

it("acquires microphone before saving preferences and identifies settings failure without contacting provider", async () => {
  const error = vi.fn();
  const save = vi.fn(async () => {
    expect(microphone).toHaveBeenCalledOnce();
    throw new Error("private detail");
  });
  const client = new AssistantVoiceClient("thread", vi.fn(), error);
  const started = client.start(preferences, "openai_live", save);
  expect(microphone).toHaveBeenCalledOnce();
  await started;
  expect(error).toHaveBeenCalledWith(
    "Voice preferences could not be saved. Please try again.",
  );
  expect(mocks.create).not.toHaveBeenCalled();
  expect(track.stop).toHaveBeenCalledOnce();
});

it.each(["openai_live", "xai_realtime"] as const)(
  "uses the gesture-prepared selected microphone for %s without recapture, then releases that owner on end",
  async (protocol) => {
    const { PreparedMicrophone } = await import("./microphone-capture");
    const prepared = new PreparedMicrophone("usb");
    expect(microphone).toHaveBeenCalledOnce();
    const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
    try {
      await client.start(
        {
          ...preferences,
          input_mode:
            protocol === "xai_realtime" ? "push_to_talk" : "automatic",
        },
        protocol,
        undefined,
        prepared,
        "different-current-selection",
      );
      expect(microphone).toHaveBeenCalledOnce();
      expect(microphone).toHaveBeenCalledWith(
        expect.objectContaining({
          audio: expect.objectContaining({ deviceId: { exact: "usb" } }),
        }),
      );
      if (protocol === "openai_live")
        expect(Peer.current.addTrack).toHaveBeenCalled();
      expect(track.enabled).toBe(false);
      Socket.current.snapshot();
      expect(track.enabled).toBe(false); // Backend admission alone is insufficient.
      if (protocol === "xai_realtime") client.hold(true);
      else
        Peer.current.channel.onmessage?.({
          data: JSON.stringify({ type: "session.started" }),
        });
      expect(track.enabled).toBe(true);
    } finally {
      await client.end();
      prepared.close();
    }
    expect(prepared.isClosed).toBe(true);
    expect(track.stop).toHaveBeenCalledOnce();
  },
);

it.each(["openai_live", "xai_realtime"] as const)(
  "opens the selected microphone synchronously on a direct %s start",
  async (protocol) => {
    const client = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
    const starting = client.start(
      {
        ...preferences,
        input_mode: protocol === "xai_realtime" ? "push_to_talk" : "automatic",
      },
      protocol,
      undefined,
      undefined,
      "selected-usb",
    );
    try {
      expect(microphone).toHaveBeenCalledExactlyOnceWith(
        expect.objectContaining({
          audio: expect.objectContaining({
            deviceId: { exact: "selected-usb" },
          }),
        }),
      );
      await starting;
      expect(mocks.create).toHaveBeenCalledOnce();
    } finally {
      await client.end();
      await starting;
    }
    expect(track.stop).toHaveBeenCalledOnce();
  },
);

it("cancelled gesture preparation cannot create a metered voice session", async () => {
  const { PreparedMicrophone } = await import("./microphone-capture");
  const prepared = new PreparedMicrophone();
  await prepared.ready;
  prepared.close();
  const error = vi.fn();
  const client = new AssistantVoiceClient("thread", vi.fn(), error);
  await client.start(preferences, "openai_live", undefined, prepared);
  expect(mocks.create).not.toHaveBeenCalled();
  expect(mocks.post).not.toHaveBeenCalled();
  expect(client.isClosed).toBe(true);
});

describe("uncertain start ownership", () => {
  it("ends an orphan with this attempt's request id and permits the next call", async () => {
    let requestId: string | undefined;
    mocks.create.mockImplementation(async (_path, options) => {
      requestId = options.body.client_request_id;
      throw new Error("lost response");
    });
    mocks.get.mockImplementation(async () => ({
      session: { ...session, client_request_id: requestId },
    }));
    const conflict = vi.fn();
    const client = new AssistantVoiceClient(
      "thread",
      vi.fn(),
      vi.fn(),
      vi.fn(),
      conflict,
    );
    await client.start(preferences);
    expect(conflict).not.toHaveBeenCalled();
    expect(mocks.post).toHaveBeenCalledWith(
      expect.stringContaining(`/${session.id}/control`),
      expect.objectContaining({ action: "end" }),
    );
    expect(client.isClosed).toBe(true);
    mocks.create.mockResolvedValue({ session, sdp_answer: "answer" });
    const next = new AssistantVoiceClient("thread", vi.fn(), vi.fn());
    await next.start(preferences);
    expect(next.isClosed).toBe(false);
    await next.end();
  });
  it("retains the foreign-call conflict and never sends End to it", async () => {
    mocks.create.mockRejectedValue(new Error("lost response"));
    mocks.get.mockResolvedValue({
      session: { ...session, client_request_id: crypto.randomUUID() },
    });
    const conflict = vi.fn();
    const client = new AssistantVoiceClient(
      "thread",
      vi.fn(),
      vi.fn(),
      vi.fn(),
      conflict,
    );
    await client.start(preferences);
    expect(conflict).toHaveBeenCalledWith(
      expect.objectContaining({ id: session.id }),
    );
    expect(mocks.post).not.toHaveBeenCalled();
  });
});
