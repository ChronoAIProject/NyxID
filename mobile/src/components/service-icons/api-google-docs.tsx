import { Path } from "react-native-svg";
import { GlyphSvg } from "./_shared";
// Google Docs mark: the outline of the full-colour one
// (frontend/public/assistant/brands/google-docs.svg), with the lines cut out.
export default function ApiGoogleDocsIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return (
    <GlyphSvg
      viewBox="32 8 128 176"
      fill="currentColor"
      data-slug="api-google-docs"
      size={size}
      color={color}
    >
      <Path d="M130.334 184L61.6 184C52.6565 184 48.1848 184 44.6375 182.596C39.5029 180.563 35.4374 176.497 33.4045 171.362C32 167.815 32 163.343 32 154.4L32 37.6C32 28.6565 32 24.1848 33.4045 20.6375C35.4374 15.5029 39.5029 11.4374 44.6375 9.40447C48.1848 8 52.6565 8 61.6 8L100 8L154.793 62.7933L154.793 62.7934C156.454 64.4543 157.285 65.2848 157.923 66.2239C158.845 67.5811 159.479 69.1131 159.785 70.725C159.997 71.8404 159.997 73.0264 159.995 75.3985C159.96 124.317 159.938 124.799 159.937 154.366C159.937 163.332 159.937 167.816 158.532 171.363C156.499 176.498 152.434 180.562 147.299 182.596C143.752 184 139.279 184 130.334 184ZM70.001 114a6 6 0 0 0 0 12h52a6 6 0 0 0 0-12zM70.001 143a6 6 0 0 0 0 12h36a6 6 0 0 0 0-12z" />
    </GlyphSvg>
  );
}
