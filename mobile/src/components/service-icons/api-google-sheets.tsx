import { Path } from "react-native-svg";
import { GlyphSvg } from "./_shared";
// Google Sheets mark: the outline of the full-colour one
// (frontend/public/assistant/brands/google-sheets.svg), with the grid lines cut out.
export default function ApiGoogleSheetsIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return (
    <GlyphSvg
      viewBox="7.96 32 176 128"
      fill="currentColor"
      data-slug="api-google-sheets"
      size={size}
      color={color}
    >
      <Path d="M150 45h4.36c8.95 0 13.42 0 16.97 1.4a20 20 0 0 1 11.23 11.24c1.4 3.54 1.4 8.02 1.4 16.96v42.8c0 8.94 0 13.41-1.4 16.96a20 20 0 0 1-11.23 11.24c-3.55 1.4-8.02 1.4-16.97 1.4H150zM167.96 130.4c0 8.94 0 13.41-1.4 16.96a20 20 0 0 1-11.23 11.24c-3.55 1.4-8.02 1.4-16.97 1.4H37.56c-8.94 0-13.41 0-16.96-1.4a20 20 0 0 1-11.23-11.24c-1.4-3.55-1.4-8.02-1.4-16.96V61.6c0-8.94 0-13.42 1.4-16.96A20 20 0 0 1 20.6 33.4C24.15 32 28.62 32 37.56 32h100.8c8.95 0 13.42 0 16.97 1.4a20 20 0 0 1 11.23 11.24c1.4 3.54 1.4 8.02 1.4 16.96zM47.96 122a6 6 0 0 0 6-6V77h58a6 6 0 0 0 0-12h-58V52a6 6 0 0 0-12 0v13h-14a6 6 0 0 0 0 12h14v39a6 6 0 0 0 6 6z" />
    </GlyphSvg>
  );
}
