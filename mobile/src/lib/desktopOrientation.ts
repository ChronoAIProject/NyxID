import { Platform } from "react-native";

type ScreenOrientation = Pick<
  typeof import("expo-screen-orientation"),
  "lockAsync" | "OrientationLock"
>;

/** A late landscape lock must finish before the departing viewer restores portrait. */
export function createDesktopOrientation(
  load: () => Promise<ScreenOrientation> = () =>
    import("expo-screen-orientation"),
  freelyRotating: () => boolean | Promise<boolean> = () => false,
) {
  let tail = Promise.resolve();
  function lock(target: "LANDSCAPE" | "PORTRAIT_UP"): Promise<void> {
    const result = tail.then(async () => {
      // iPad windows rotate/resize independently; an orientation lock would
      // disable that behavior and requires full-screen-only operation on iPad.
      if (await freelyRotating()) return;
      const native = await load();
      await native.lockAsync(native.OrientationLock[target]);
    });
    // Keep failures visible to this caller without poisoning later cleanup/retry.
    tail = result.catch(() => {});
    return result;
  }
  return {
    lockDesktopLandscape: () => lock("LANDSCAPE"),
    restorePortrait: () => lock("PORTRAIT_UP"),
  };
}

// Load expo-screen-orientation only when used so older development clients
// can still open management pages.
export const { lockDesktopLandscape, restorePortrait } =
  createDesktopOrientation(
    undefined,
    () => Platform.OS === "ios" && Platform.isPad,
  );
