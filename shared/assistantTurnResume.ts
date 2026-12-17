type ReplyResponse = {
  status: number;
  headers: { get(name: string): string | null };
  body: ReadableStream<Uint8Array> | null;
};

type ResumePosition = { conversation: string; cursor: number | null };

type ReplySubscription = {
  signal: AbortSignal;
  initialController?: AbortController;
  resumeSignal?: () => AbortSignal;
  waitForConnection?: (signal: AbortSignal) => Promise<void>;
  position: () => ResumePosition | undefined;
  read: (body: ReadableStream<Uint8Array>, attempt: AbortController) => Promise<void>;
  refresh: () => Promise<unknown>;
  open: (url: string, signal: AbortSignal) => Promise<ReplyResponse>;
};

function backoff(signal: AbortSignal, ms: number) {
  return new Promise<void>((resolve) => {
    function finish() {
      clearTimeout(timer);
      signal.removeEventListener("abort", finish);
      resolve();
    }
    const timer = setTimeout(finish, ms);
    signal.addEventListener("abort", finish, { once: true });
    if (signal.aborted) finish();
  });
}

function permanentFailure(error: unknown): boolean {
  if (!error || typeof error !== "object") return false;
  const status = "statusCode" in error ? error.statusCode : "status" in error ? error.status : undefined;
  return status === 400 || status === 401 || status === 403 || status === 404 || status === 410;
}

export async function readTurnSubscription(initial: ReplyResponse, options: ReplySubscription) {
  const { signal, resumeSignal = () => signal, position, read, refresh, open } = options;
  const turn = initial.headers.get("X-NyxID-Turn-Id");
  if (!initial.body) throw new Error("Missing reply stream");
  const first = options.initialController ?? new AbortController();
  const stopFirst = () => first.abort();
  signal.addEventListener("abort", stopFirst, { once: true });
  let interruption: unknown;
  try {
    if (signal.aborted) throw new Error("Cancelled");
    await read(initial.body, first);
    return;
  } catch (error) {
    if (!turn || resumeSignal().aborted || signal.aborted || !position() || permanentFailure(error)) throw error;
    interruption = error;
  } finally {
    signal.removeEventListener("abort", stopFirst);
  }
  for (const delay of [300, 900, 2400, 5000]) {
    const attemptSignal = resumeSignal();
    if (!position() || signal.aborted || attemptSignal.aborted) break;
    await options.waitForConnection?.(attemptSignal);
    await backoff(attemptSignal, delay);
    const point = position();
    if (signal.aborted || !point) break;
    if (attemptSignal.aborted) continue;

    let settled = false;
    // An existing gap needs a matching checkpoint before reconnect can own
    // the cursor. The readers already applied some events beyond that gap.
    if (point.cursor !== null) {
      const url = `/assistant/nyxagent/conversations/${encodeURIComponent(point.conversation)}/turns/${encodeURIComponent(turn)}/events?after_cursor=${point.cursor}`;
      const request = new AbortController();
      const cancel = () => request.abort();
      signal.addEventListener("abort", cancel, { once: true });
      attemptSignal.addEventListener("abort", cancel, { once: true });
      const timeout = setTimeout(cancel, 15000);
      try {
        const response = await open(url, request.signal);
        clearTimeout(timeout);
        if (signal.aborted || !position()) break;
        if (attemptSignal.aborted) continue;
        if (permanentFailure(response)) break;
        settled = response.status === 204;
        if (!request.signal.aborted && response.status === 200 && response.body &&
            response.headers.get("content-type")?.includes("text/event-stream")) {
          await read(response.body, request);
          return;
        }
      } catch (failure) {
        if (signal.aborted || permanentFailure(failure)) throw failure;
        if (attemptSignal.aborted) continue;
      } finally {
        clearTimeout(timeout);
        signal.removeEventListener("abort", cancel);
        attemptSignal.removeEventListener("abort", cancel);
        request.abort();
      }
    }
    if (signal.aborted || !position()) break;
    if (attemptSignal.aborted) continue;
    try {
      await refresh();
    } catch (failure) {
      if (permanentFailure(failure)) throw failure;
    }
    if (settled) break;
  }
  throw interruption;
}
