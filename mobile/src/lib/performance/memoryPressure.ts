export type MemorySignal = {
  signal: "warning" | "termination";
  source:
    | "ios_uikit"
    | "ios_metrickit_memory_resource_limit"
    | "ios_metrickit_memory_pressure"
    | "android_component_callbacks"
    | "android_application_exit_info";
  app_state: "foreground" | "background" | "unknown";
  count: number;
};

export interface MemoryPressureBridge {
  readMemorySignals?(): Promise<unknown>;
  addListener?(
    event: "onMemorySignal",
    listener: () => void,
  ): { remove(): void };
}

function safeSignal(
  platform: string,
  value: unknown,
): MemorySignal | undefined {
  if (!value || typeof value !== "object") return;
  const { signal, source, app_state, count } = value as Partial<MemorySignal>;
  if (
    (app_state !== "foreground" &&
      app_state !== "background" &&
      app_state !== "unknown") ||
    typeof count !== "number" ||
    !Number.isSafeInteger(count) ||
    count <= 0
  )
    return;

  switch (source) {
    case "ios_uikit":
      if (platform !== "ios" || signal !== "warning") return;
      break;
    case "ios_metrickit_memory_resource_limit":
      if (
        platform !== "ios" ||
        signal !== "termination" ||
        app_state === "unknown"
      )
        return;
      break;
    case "ios_metrickit_memory_pressure":
      if (
        platform !== "ios" ||
        signal !== "termination" ||
        app_state !== "background"
      )
        return;
      break;
    case "android_component_callbacks":
      if (platform !== "android" || signal !== "warning") return;
      break;
    case "android_application_exit_info":
      if (platform !== "android" || signal !== "termination") return;
      break;
    default:
      return;
  }
  return { signal, source, app_state, count };
}

// OS-delivered counts can arrive after a later launch. A wake-up carries no
// data; read the native grant-scoped counts once and submit them in order.
export function createMemoryPressureObserver(
  native: MemoryPressureBridge | null,
  platform: string,
  currentEpoch: () => number | null,
  submit: (epoch: number, row: MemorySignal) => Promise<void>,
) {
  let enabled = false;
  let reading = false;
  let readAgain = false;
  let disposed = false;
  let subscription: { remove(): void } | undefined;

  async function drain() {
    const epoch = currentEpoch();
    if (!enabled || disposed || epoch === null || !native?.readMemorySignals)
      return;
    if (reading) {
      readAgain = true;
      return;
    }
    reading = true;
    try {
      const result = await native.readMemorySignals();
      if (!Array.isArray(result)) return;
      for (const value of result) {
        if (disposed || epoch !== currentEpoch()) break;
        const row = safeSignal(platform, value);
        if (row) await submit(epoch, row);
      }
    } catch {
      // Measurement is best effort. Never block startup or retain a transport retry.
    } finally {
      reading = false;
      if (readAgain) {
        readAgain = false;
        void drain();
      }
    }
  }

  return {
    update(active: boolean) {
      enabled =
        active && currentEpoch() !== null && !!native?.readMemorySignals;
      if (enabled) {
        subscription ??= native?.addListener?.("onMemorySignal", drain);
        void drain();
      } else {
        subscription?.remove();
        subscription = undefined;
      }
    },
    dispose() {
      disposed = true;
      subscription?.remove();
    },
  };
}
