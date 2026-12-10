import { useEffect, useRef, useState } from "react";
import { AppState, Platform } from "react-native";
import { openBrowserAsync } from "expo-web-browser";

export function useAccountWebsite() {
  const active = useRef<AbortController | null>(null);
  const manualReturn = useRef<(() => void) | null>(null);
  const [waitingForReturn, setWaitingForReturn] = useState(false);
  useEffect(() => () => active.current?.abort(), []);

  const openWebsite = async (url: string): Promise<boolean> => {
    const controller = new AbortController();
    active.current = controller;
    const { signal } = controller;
    let stopWaiting = () => {};
    try {
      if (Platform.OS === "android") {
        // Chrome Custom Tabs report launch immediately. Subscribe before launch
        // so an immediate return also waits for the foreground transition.
        let backgrounded = false;
        let blurred = false;
        let launched = false;
        const returned = new Promise<boolean>((resolve) => {
          signal.addEventListener("abort", () => resolve(false), { once: true });
          manualReturn.current = () => resolve(true);
          const subscription = AppState.addEventListener("change", (state) => {
            if (state === "background") backgrounded = true;
            if (state === "active" && backgrounded) resolve(true);
          });
          // A completed focus cycle during launch can belong to transient system UI.
          const blur = AppState.addEventListener("blur", () => { blurred = true; });
          const focus = AppState.addEventListener("focus", () => {
            if (blurred && AppState.currentState === "active") {
              if (launched) resolve(true);
              blurred = false;
            }
          });
          stopWaiting = () => { subscription.remove(); blur.remove(); focus.remove(); };
        });
        const result = await openBrowserAsync(url);
        if (result.type === "opened") {
          launched = true;
          if (!signal.aborted) setWaitingForReturn(true);
          return (await returned) && !signal.aborted;
        }
        return false;
      }

      const result = await openBrowserAsync(url);
      return !signal.aborted && (result.type === "dismiss" || result.type === "cancel");
    } finally {
      stopWaiting();
      if (active.current === controller) {
        active.current = null;
        manualReturn.current = null;
        if (!signal.aborted) setWaitingForReturn(false);
      }
    }
  };

  return {
    openWebsite,
    waitingForReturn,
    confirmReturn: () => manualReturn.current?.(),
  };
}
