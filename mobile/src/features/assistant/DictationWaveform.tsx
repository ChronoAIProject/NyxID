import { useEffect, useRef, useState } from "react";
import { StyleSheet, View, type ViewStyle } from "react-native";
import Animated, {
  type SharedValue,
  useAnimatedStyle,
  useSharedValue,
  withTiming,
} from "react-native-reanimated";
import { useReducedMotion } from "../../lib/accessibility/useReducedMotion";
import { useTheme } from "../../theme/ThemeContext";

export type LevelSubscription = (
  listener: (level: number) => void,
) => () => void;

function WaveformBar({
  levels,
  age,
  height,
  minimumHeight,
  style,
}: {
  levels: SharedValue<number[]>;
  age: number;
  height: number;
  minimumHeight: number;
  style: ViewStyle;
}) {
  const animatedStyle = useAnimatedStyle(() => {
    const level = levels.value[age];
    if (level === undefined) return { height: minimumHeight };
    return {
      height: withTiming(minimumHeight + level * (height - minimumHeight), {
        duration: 75,
      }),
    };
  });
  return <Animated.View style={[style, animatedStyle]} />;
}

/** Shared native level line: newest sample trails, silence is a row of dots. */
export function DictationWaveform({
  subscribe,
  active = true,
  height = 22,
  barWidth = 2,
  barGap = 3,
  minimumHeight = 2,
  color,
}: {
  subscribe: LevelSubscription;
  active?: boolean;
  height?: number;
  barWidth?: number;
  barGap?: number;
  minimumHeight?: number;
  /** Defaults to secondary text; a filled control passes its content colour. */
  color?: string;
}) {
  const { colors } = useTheme();
  const reducedMotion = useReducedMotion();
  const [width, setWidth] = useState(0);
  const levels = useSharedValue<number[]>([]);
  const count = Math.max(0, Math.floor((width + barGap) / (barWidth + barGap)));
  const capacity = useRef(count);
  capacity.current = count;
  useEffect(() => {
    if (!active || reducedMotion) return;
    let history: number[] = [];
    const unsubscribe = subscribe((level) => {
      history = [Math.max(0, Math.min(1, level)), ...history].slice(
        0,
        Math.max(1, capacity.current),
      );
      levels.value = history;
    });
    return () => {
      unsubscribe();
      levels.value = [];
    };
  }, [subscribe, active, reducedMotion, levels]);
  const barStyle = {
    width: barWidth,
    borderRadius: barWidth / 2,
    backgroundColor: color ?? colors.textSecondary,
  };
  return (
    <View
      testID="dictation-waveform"
      accessibilityElementsHidden
      importantForAccessibility="no-hide-descendants"
      onLayout={(event) => setWidth(event.nativeEvent.layout.width)}
      style={[styles.wave, { height, gap: barGap }]}
    >
      {Array.from({ length: count }, (_, index) => (
        <WaveformBar
          key={count - index}
          age={count - index - 1}
          levels={levels}
          height={height}
          minimumHeight={minimumHeight}
          style={barStyle}
        />
      ))}
    </View>
  );
}
const styles = StyleSheet.create({
  wave: {
    flex: 1,
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "flex-end",
    overflow: "hidden",
  },
});
