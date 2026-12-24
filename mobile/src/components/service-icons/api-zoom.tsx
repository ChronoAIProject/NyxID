import { Path } from "react-native-svg";
import { GlyphSvg } from "./_shared";
// Zoom's "Z", cut from the full-colour mark (frontend/public/assistant/brands/zoom.svg).
export default function ApiZoomIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return (
    <GlyphSvg
      viewBox="51.968 47.872 152.064 160"
      fill="currentColor"
      data-slug="api-zoom"
      size={size}
      color={color}
    >
      <Path d="M204.032 207.872H75.008c-8.448 0-16.64-4.608-20.48-12.032c-4.608-8.704-2.816-19.2 4.096-26.112l89.856-89.856H83.968c-17.664 0-32-14.336-32-32h118.784c8.448 0 16.64 4.608 20.48 12.032c4.608 8.704 2.816 19.2-4.096 26.112l-89.6 90.112h74.496c17.664 0 32 14.08 32 31.744" />
    </GlyphSvg>
  );
}
