import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath, URL } from "node:url";
import { hookHarness } from "./assistantHookTestHarness";

test("the shared waveform follows bounded native samples, resizes and stays still under Reduce Motion", () => {
  let reduced = false;
  let active = true;
  const levels = { value: [] as number[] };
  const durations: number[] = [];
  const listeners = new Set<(level: number) => void>();
  const subscribe = (listener: (level: number) => void) => {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  };
  const h = hookHarness<any>({
    "react/jsx-runtime": {
      jsx: (type: unknown, props: unknown) => ({ type, props }),
      jsxs: (type: unknown, props: unknown) => ({ type, props }),
    },
    "react-native": { View: "View", StyleSheet: { create: (s: unknown) => s } },
    "react-native-reanimated": {
      View: "Animated.View",
      useSharedValue: () => levels,
      useAnimatedStyle: (read: () => unknown) => read(),
      withTiming: (height: number, options: { duration: number }) => {
        durations.push(options.duration);
        return height;
      },
    },
    "../../theme/ThemeContext": {
      useTheme: () => ({ colors: { textSecondary: "ink" } }),
    },
    "../../lib/accessibility/useReducedMotion": {
      useReducedMotion: () => reduced,
    },
  });
  const { DictationWaveform } = h.load(
    fileURLToPath(new URL("./DictationWaveform.tsx", import.meta.url)),
  ) as { DictationWaveform: (props: any) => any };
  h.mount(() => DictationWaveform({ subscribe, height: 22, active }));
  h.value().props.onLayout({ nativeEvent: { layout: { width: 15 } } });
  h.flush();
  const heights = () =>
    Array.from(h.value().props.children, (bar: any) =>
      bar.type(bar.props).props.style[1].height,
    );
  const tree = h.value();
  for (const listener of listeners) {
    listener(-1);
    listener(0.5);
    listener(2);
  }
  h.flush();
  assert.equal(h.value(), tree, "new levels do not rerender the row");
  assert.deepEqual(heights(), [2, 12, 22]);
  assert.deepEqual(durations, [75, 75, 75]);
  h.value().props.onLayout({ nativeEvent: { layout: { width: 10 } } });
  h.flush();
  assert.deepEqual(heights(), [12, 22]);
  for (const listener of listeners) listener(0);
  assert.deepEqual(heights(), [22, 2]);
  for (const listener of listeners) listener(0);
  assert.deepEqual(heights(), [2, 2]);
  for (const listener of listeners) listener(1);
  active = false;
  h.render();
  assert.equal(listeners.size, 0);
  assert.deepEqual(heights(), [2, 2]);
  active = true;
  h.render();
  assert.deepEqual(heights(), [2, 2]);
  for (const listener of listeners) listener(1);
  assert.deepEqual(heights(), [2, 22]);
  durations.length = 0;
  reduced = true;
  h.render();
  assert.equal(listeners.size, 0);
  assert.deepEqual(heights(), [2, 2]);
  assert.equal(durations.length, 0);
  reduced = false;
  h.render();
  assert.equal(listeners.size, 1);
  h.unmount();
  assert.equal(listeners.size, 0);
});
