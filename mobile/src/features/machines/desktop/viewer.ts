import { translateApp } from '../../../i18n/appTranslation';
import { desktopActivity, desktopFrame, desktopInput, desktopInputValue, type DesktopFrame } from './protocol';

export type ViewerState = { controls?: boolean; taking?: boolean; phase:
    | 'connecting' | 'watching' | 'attention' | 'reconnecting' | 'waiting-network' | 'unavailable'; label: string;
};
const noteOutcomes = ['applied', 'accepted', 'unavailable', 'failed', 'unconfirmed', 'conflict'] as const;
export type NoteOutcome = typeof noteOutcomes[number];
export type TaskNote = {
  request_id: string;
  turn_id: string;
  desktop_session_id: string;
  text: string;
};
export type ViewSocket = {
  readyState: number;
  binaryType: string;
  onopen: (() => void) | null;
  onmessage: ((event: { data: unknown }) => void) | null;
  onclose: ((event: { code: number; reason?: string }) => void) | null;
  onerror: (() => void) | null;
  bufferedAmount?: number;
  send(value: string | ArrayBuffer): void;
  close(): void;
};
type Clock = {
  now(): number;
  random(): number;
  later(callback: () => void, milliseconds: number): unknown;
  cancel(timer: unknown): void;
};
const systemClock: Clock = {
  now: () => Date.now(), random: () => Math.random(),
  later: (callback, ms) => setTimeout(callback, ms), cancel: timer => clearTimeout(timer as ReturnType<typeof setTimeout>),
};
const MAX_RETRIES = 4;
const LIVENESS_MS = 30_000;
const FIRST_FRAME_MS = 12_000;
const CONTROLLERS = ['agent', 'owner', 'requested', 'taking', 'returning'];
type Interruption = 'unknown' | 'node-offline';
const interruptionLabel = (cause: Interruption) => cause === 'node-offline'
  ? translateApp('Remote machine is offline.')
  : translateApp('Desktop connection interrupted.');
// These are server authority/runtime refusals, not session logout signals.
export function terminalDesktopFailure(cause: unknown): boolean {
  const error = cause as { statusCode?: number; errorCode?: number; error_code?: number;
  } | null;
  return (
    !!error && ([400, 401, 403, 404, 405, 410, 426].includes(error.statusCode ?? 0) ||
    [8000, 12400, 12401, 12408, 12409, 12413, 12415, 12416, 12419, 12420, 12421].includes(error.errorCode ?? error.error_code ?? 0)));
}
export function refusalLabel(cause: unknown): string {
  const error = cause as { errorCode?: unknown; error_code?: unknown; message?: unknown;
  } | null;
  const code = error?.errorCode ?? error?.error_code;
  const known: Record<number, string> = {
    12408: translateApp(
      'The machine owner is controlling this desktop. Wait for them to hand it back.',
    ),
    12420: translateApp('Your permission to use this desktop was revoked.'),
    12421: translateApp(
      'Desktop authority is stale. Retry after permissions refresh.',
    ),
    12400: translateApp('Desktop capability is disabled on this machine.'),
    12401: translateApp('You do not have permission to control this desktop.'),
    12419: translateApp(
      'This machine needs an update before opening this desktop.',
    ),
  };
  if (typeof code === 'number' && known[code]) return known[code];
  if (typeof error?.message === 'string' && error.message.trim()) return error.message.slice(0, 500);
  return (typeof code === 'number' && Number.isInteger(code) ? translateApp('Desktop permission or runtime unavailable (code {{code}}).', { code: code}) : translateApp('Desktop permission or runtime unavailable.'));
}

let stopActiveViewer: (() => void) | undefined;

/** Owns the socket/control grant. Renderer input cannot acquire control.
 * A reconnect clears the explicit human intent and requires another takeover. */
export function createDesktopViewer(deps: {
  current(): boolean;
  connect(signal: AbortSignal): Promise<ViewSocket>;
  state(value: ViewerState): void;
  frame(value: DesktopFrame): void;
  clear(): void;
  invalidated?(): void;
  noteSupport?(sessionId?: string): void;
  noteResult?(requestId: string, outcome: NoteOutcome): void;
  clock?: Clock;
}) {
  stopActiveViewer?.();
  const clock = deps.clock ?? systemClock;
  let stopped = false;
  let socket: ViewSocket | undefined;
  let session = '';
  let controls = false, taking = false, intent = false, sequence = 0n;
  let inputWindow = 0, inputCount = 0;
  let attempt = 0;
  let started = false;
  let online = true;
  let recovering = false;
  let interruption: Interruption = 'unknown';
  let lastLive = 0;
  let firstFrameDeadline = 0;
  let requestedFirstFrame = false;
  let drawnAt: number | undefined;
  let controller = 'agent';
  let hasReason = false;
  let refreshAt = -Infinity;
  let retryTimer: unknown;
  let watchTimer: unknown;
  let errorTimer: unknown;
  let pendingConnect: AbortController | undefined;
  let generation = 0;
  let supportsNote = false;
  const active = () => !stopped && deps.current();
  const returnControl = () => {
    if (intent && (controls || taking) && socket?.readyState === 1) {
      try { socket.send('{"type":"hand_back","note":""}'); } catch { /* Best effort before clearing the grant. */ }
    }
    controls = false; taking = false; intent = false;
  };
  const detach = () => {
    generation++;
    const previous = socket;
    // Returning an explicitly acquired control lease never stops the task.
    returnControl();
    socket = undefined; session = ''; sequence = 0n; inputCount = 0;
    supportsNote = false;
    deps.noteSupport?.();
    controller = 'agent'; hasReason = false;
    firstFrameDeadline = 0; requestedFirstFrame = false; drawnAt = undefined; refreshAt = -Infinity;
    clock.cancel(retryTimer); clock.cancel(watchTimer); clock.cancel(errorTimer);
    pendingConnect?.abort(); pendingConnect = undefined;
    if (previous) {
      previous.onopen = null; previous.onmessage = null; previous.onclose = null; previous.onerror = null;
      previous.close();
    }
    deps.clear();
  };
  const stop = () => {
    if (stopped) return;
    stopped = true;
    detach();
    if (stopActiveViewer === stop) stopActiveViewer = undefined;
  };
  const requireActive = () => {
    if (active()) return true;
    const invalidated = !stopped && !deps.current();
    stop();
    if (invalidated) deps.invalidated?.();
    return false;
  };
  stopActiveViewer = stop;
  const unavailable = (label: string) => {
    if (!requireActive()) return;
    stop();
    deps.state({ phase: 'unavailable', label });
  };
  const publishView = () => {
    const attention = controller === 'owner' || controller === 'requested' || hasReason;
    deps.state({ phase: attention ? 'attention' : 'watching', controls, taking, label: controls
      ? translateApp('You are controlling this desktop')
      : taking ? translateApp('Taking control…')
        : controller === 'owner' ? translateApp('Owner is controlling elsewhere')
          : attention ? translateApp('Needs owner attention')
            : translateApp('Watching the desktop'),
    });
  };
  const refresh = () => {
    if (!requireActive()) return;
    if (session && socket?.readyState === 1 && clock.now() - refreshAt >= 1000) {
      refreshAt = clock.now();
      // Do not expose a generic send method to UI or the renderer.
      try { socket.send('{"type":"refresh_frame"}'); } catch { reconnect(); }
    }
  };
  const waitForNetwork = () => deps.state({
    phase: 'waiting-network', label: translateApp('Waiting for network…'),
  });
  const reconnect = (cause: Interruption = 'unknown') => {
    if (!requireActive()) return;
    interruption = cause;
    detach();
    if (attempt >= MAX_RETRIES) { unavailable(interruptionLabel(interruption)); return; }
    if (!online) { waitForNetwork(); return; }
    const delay = 1000 * 2 ** attempt * (0.75 + clock.random() * 0.5);
    deps.state({ phase: 'reconnecting', label: interruptionLabel(interruption),
    });
    const expected = generation;
    retryTimer = clock.later(() => {
      if (generation === expected) void connect();
    }, delay);
  };
  const transportLost = (cause: Interruption = 'unknown') => {
    if (recovering) reconnect(cause);
    else unavailable(interruptionLabel(cause));
  };
  const watch = (expected: number) => {
    if (expected !== generation || !requireActive()) return;
    const now = clock.now();
    // Session/state messages prove liveness; an idle desktop may send no JPEGs.
    if (now - lastLive >= LIVENESS_MS) { transportLost(); return; }
    if (firstFrameDeadline && now >= firstFrameDeadline) {
      if (requestedFirstFrame) { reconnect(); return; }
      requestedFirstFrame = true;
      firstFrameDeadline = now + FIRST_FRAME_MS;
      refresh();
      if (expected !== generation) return;
    }
    watchTimer = clock.later(() => watch(expected), 100);
  };
  const connect = async () => {
    if (!requireActive()) return;
    if (!online) { waitForNetwork(); return; }
    if (recovering) {
      if (attempt >= MAX_RETRIES) { unavailable(interruptionLabel(interruption)); return; }
      attempt++;
    }
    deps.state({ phase: recovering ? 'reconnecting' : 'connecting', label: recovering
      ? interruptionLabel(interruption) : translateApp('Connecting to the desktop…'),
    });
    const expected = generation;
    const pending = new AbortController();
    pendingConnect = pending;
    lastLive = clock.now(); watch(expected);
    try {
      const ws = await deps.connect(pending.signal);
      if (generation !== expected || !requireActive()) { ws.close(); return; }
      pendingConnect = undefined;
      socket = ws; ws.binaryType = 'arraybuffer';
      const owned = () => socket === ws && requireActive();
      ws.onmessage = event => {
        if (!owned()) return;
        if (event.data instanceof ArrayBuffer) {
          if (!session) return;
          if (desktopActivity(event.data, session)) return;
          const frame = desktopFrame(event.data, session);
          if (frame) deps.frame(frame); else refresh();
          return;
        }
        if (typeof event.data !== 'string' || event.data.length > 16_384) return;
        try {
          const value = JSON.parse(event.data) as Record<string, unknown>;
          if (value.type === 'error') {
            if (value.code === 'node_offline') {
              transportLost('node-offline');
              return;
            }
            returnControl();
            if (terminalDesktopFailure(value)) unavailable(refusalLabel(value));
            else deps.state({ phase: 'attention', controls: false, label: refusalLabel(value) });
            return;
          }
          if (value.type === 'connected') {
            if (session) return;
            if (typeof value.session_id !== 'string' || !/^[\da-f]{8}(-[\da-f]{4}){3}-[\da-f]{12}$/i.test(value.session_id)) {
              unavailable(
                translateApp('The server returned unsupported desktop data.'),
              ); return;
            }
            session = value.session_id;
            supportsNote = value.task_handoff_note === true;
            deps.noteSupport?.(supportsNote ? session : undefined);
            recovering = true;
            lastLive = clock.now();
            firstFrameDeadline = lastLive + FIRST_FRAME_MS;
            if (typeof value.controller === 'string') controller = value.controller;
            hasReason = !!value.reason;
            deps.state({ phase: attempt > 0 ? 'reconnecting' : 'connecting',
              label: translateApp('Waiting for the desktop image…') });
          }
          if (session && value.type === 'hand_back_note' && typeof value.request_id === 'string') {
            const outcome = noteOutcomes.find(entry => entry === value.outcome);
            if (outcome) deps.noteResult?.(value.request_id, outcome);
          }
          if (session && value.type === 'state' && typeof value.controls === 'boolean' &&
              typeof value.controller === 'string' && CONTROLLERS.includes(value.controller)) {
            lastLive = clock.now();
            controller = value.controller;
            hasReason = !!value.reason;
            if (drawnAt !== undefined && lastLive - drawnAt >= LIVENESS_MS) attempt = 0;
            controls = drawnAt !== undefined && intent && value.controls && controller === 'owner';
            if (controls) taking = false;
            if (!taking && !controls) intent = false;
            if (drawnAt !== undefined) publishView();
          }
        } catch { unavailable(
            translateApp('The server returned unsupported desktop data.'),
          ); }
      };
      ws.onclose = event => {
        if (!owned()) return;
        if (event.code === 1013 && event.reason === 'node_offline') {
          transportLost('node-offline');
          return;
        }
        // RN reports a failed upgrade as 1006 and supplies the native reason.
        const status = !session && event.code === 1006 ? event.reason?.match(
          /^(?:Expected HTTP 101 response but was ['"]?(\d{3})\b|Invalid status code (\d{3})\b)/i,
        ) : undefined;
        if ([1000, 1002, 1003, 1008, 1010].includes(event.code) ||
            (status && terminalDesktopFailure({ statusCode: Number(status[1] ?? status[2]) }))) {
          unavailable(event.reason === 'Desktop session ended'
            ? translateApp('Desktop session ended')
            : event.reason?.trim().slice(0, 500) || translateApp('Desktop unavailable. Retry to reconnect.'));
        } else transportLost();
      };
      ws.onerror = () => {
        if (!owned()) return;
        // Let the close event supply a policy code or failed upgrade status.
        clock.cancel(errorTimer);
        errorTimer = clock.later(() => { if (owned()) transportLost(); }, 1000);
      };
    } catch (cause) {
      if (generation !== expected || !requireActive()) return;
      if (terminalDesktopFailure(cause)) unavailable(refusalLabel(cause));
      else transportLost();
    }
  };
  const takeControl = () => {
    if (!requireActive() || drawnAt === undefined || socket?.readyState !== 1 || controls || taking) return;
    intent = true; taking = true;
    deps.state({ phase: 'attention', controls: false, taking: true, label: translateApp('Taking control…'),
    });
    try { socket.send('{"type":"take_control"}'); } catch { reconnect(); }
  };
  const handBack = () => {
    if (!intent || (!controls && !taking)) return;
    returnControl();
    deps.state({ phase: 'watching', controls: false, label: translateApp('Returning control…'),
    });
  };
  const taskNoteAvailable = (note: TaskNote) =>
    requireActive() && supportsNote && note.desktop_session_id === session && socket?.readyState === 1;
  const handBackWithNote = (note: TaskNote) => {
    if (!taskNoteAvailable(note) || !intent || !controls || !socket) return false;
    controls = false; taking = false; intent = false;
    try {
      socket.send(JSON.stringify({ type: 'hand_back', task_note: note }));
      deps.state({ phase: 'watching', controls: false, label: translateApp('Returning control…') });
      return true;
    } catch {
      reconnect();
      return false;
    }
  };
  const checkNote = (note: TaskNote) => {
    if (!taskNoteAvailable(note) || controls || taking || !socket) return false;
    try {
      socket.send(JSON.stringify({ type: 'hand_back_note_status', task_note: note }));
      return true;
    } catch {
      reconnect();
      return false;
    }
  };
  // True means queued on this socket, not acknowledged or executed remotely.
  const input = (value: unknown): boolean => {
    if (!requireActive()) return false;
    if (!intent || !controls || !session || socket?.readyState !== 1 || (socket.bufferedAmount ?? 0) > 65536) return false;
    const command = desktopInputValue(value);
    if (!command) return false;
    if (clock.now() - inputWindow >= 1000) { inputWindow = clock.now(); inputCount = 0; }
    if (inputCount >= 60) return false;
    let frame: ArrayBuffer;
    try { frame = desktopInput(session, sequence + 1n, command); }
    catch { return false; /* Invalid/oversized input never leaves the client. */ }
    try {
      socket.send(frame); inputCount++; sequence++;
      return true;
    } catch {
      // Delivery is unknown; clear authority and never replay the input.
      reconnect();
      return false;
    }
  };
  const stopTask = () => {
    if (!active() || !intent || !controls || socket?.readyState !== 1) return;
    try { socket.send('{"type":"stop"}'); } catch { reconnect(); }
  };
  const setOnline = (next: boolean) => {
    if (next === online) return;
    online = next;
    if (!started || !requireActive()) return;
    if (online) void connect();
    else {
      interruption = 'unknown';
      detach();
      waitForNetwork();
    }
  };
  const frameDrawn = () => {
    if (!requireActive() || !session) return false;
    if (drawnAt === undefined) {
      drawnAt = clock.now();
      firstFrameDeadline = 0;
      publishView();
    }
    return true;
  };
  const start = () => {
    if (started) return;
    started = true;
    void connect();
  };
  return { start, stop, setOnline, frameDrawn, refresh, takeControl, handBack, handBackWithNote, checkNote, input, stopTask, fail: unavailable };
}
