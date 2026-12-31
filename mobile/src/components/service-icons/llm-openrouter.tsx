import { Path } from "react-native-svg";
import { GlyphSvg } from "./_shared";
// OpenRouter mark from SVG Logos (CC0), the same drawing as the full-colour one
// (frontend/public/assistant/brands/openrouter.svg).
export default function LlmOpenRouterIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return (
    <GlyphSvg
      viewBox="0 0 256 181"
      fill="currentColor"
      data-slug="llm-openrouter"
      size={size}
      color={color}
    >
      <Path d="M198.973 0c29.97 0 54.265 24.296 54.265 54.265s-24.294 54.266-54.265 54.266l53.826 53.826c6.838 6.837 1.995 18.528-7.673 18.528H90.442C40.492 180.885 0 140.392 0 90.442S40.492 0 90.442 0zM90.443 36.177c-29.97 0-54.266 24.295-54.266 54.265s24.295 54.265 54.265 54.265s54.265-24.295 54.265-54.265s-24.295-54.265-54.265-54.265" />
    </GlyphSvg>
  );
}
