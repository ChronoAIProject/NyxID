import {
  useCallback,
  useLayoutEffect,
  useRef,
  useSyncExternalStore,
} from "react";
import { Platform, type ModalProps } from "react-native";
import { launchSurfaceState } from "./launchSurfaceState";

export function useLaunchSurfaceState() {
  return useSyncExternalStore(
    launchSurfaceState.subscribe,
    launchSurfaceState.getSnapshot,
  );
}

/** Retain coverage through the native dismissal, including overlapping Modals. */
export function useLaunchSurfaceCover(
  visible: boolean,
  animationType: ModalProps["animationType"] = "none",
) {
  const currentVisible = useRef(visible);
  currentVisible.current = visible;
  const release = useRef<(() => void) | undefined>(undefined);
  const dismiss = useCallback(() => {
    if (currentVisible.current) return;
    release.current?.();
    release.current = undefined;
  }, []);

  useLayoutEffect(() => {
    if (visible) {
      release.current ??= launchSurfaceState.cover();
    } else if (Platform?.OS !== "ios" && release.current) {
      if (animationType === "none") dismiss();
      else {
        // Android exposes no Modal onDismiss. Match the existing native-sheet
        // guard: keep coverage beyond its 300ms window exit animation.
        const timer = setTimeout(dismiss, 350);
        return () => clearTimeout(timer);
      }
    }
  }, [visible, animationType, dismiss]);
  useLayoutEffect(
    () => () => {
      release.current?.();
      release.current = undefined;
    },
    [],
  );
  return dismiss;
}
