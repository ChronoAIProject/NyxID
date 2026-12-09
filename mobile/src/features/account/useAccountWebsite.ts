import { useEffect, useRef } from "react";
import { AppState, Platform } from "react-native";
import { openBrowserAsync } from "expo-web-browser";

export function useAccountWebsite() {
  const active = useRef<AbortController | null>(null);
  useEffect(() => () => active.current?.abort(), []);

  return async (url: string): Promise<boolean> => {
    const controller = new AbortController();
    active.current = controller;
    const { signal } = controller;
    let stopWaiting = () => {};
    try {
      if (Platform.OS === "android") {
        // Chrome Custom Tabs report launch immediately. Subscribe before launch
        // so an immediate return also waits for the foreground transition.
        let leftApp = false;
        const returned = new Promise<boolean>((resolve) => {
          signal.addEventListener("abort", () => resolve(false), { once: true });
          const subscription = AppState.addEventListener("change", (state) => {
            if (state === "background") leftApp = true;
            if (state === "active" && leftApp) resolve(true);
          });
          // Multi-window Android can keep both activities resumed. Window focus
          // still distinguishes returning to NyxID from merely opening a tab.
          const blur = AppState.addEventListener("blur", () => { leftApp = true; });
          const focus = AppState.addEventListener("focus", () => {
            if (leftApp && AppState.currentState === "active") resolve(true);
          });
          stopWaiting = () => { subscription.remove(); blur.remove(); focus.remove(); };
        });
        const result = await openBrowserAsync(url);
        if (result.type === "opened") return (await returned) && !signal.aborted;
        return false;
      }

      const result = await openBrowserAsync(url);
      return !signal.aborted && (result.type === "dismiss" || result.type === "cancel");
    } finally {
      stopWaiting();
      if (active.current === controller) active.current = null;
    }
  };
}
