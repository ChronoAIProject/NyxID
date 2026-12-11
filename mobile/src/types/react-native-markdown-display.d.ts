import "react-native-markdown-display";
import type { TextStyle, ViewStyle } from "react-native";

declare module "react-native-markdown-display" {
  export const styles: Record<string, TextStyle & ViewStyle>;
  export function removeTextStyleProps(style: TextStyle & ViewStyle): ViewStyle;
}
