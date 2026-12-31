import { Path } from "react-native-svg";
import { GlyphSvg } from "./_shared";
// Gmail mark: the outline of the full-colour one (frontend/public/assistant/brands/gmail.svg).
export default function ApiGoogleGmailIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return (
    <GlyphSvg
      viewBox="8 26 176 140"
      fill="currentColor"
      data-slug="api-google-gmail"
      size={size}
      color={color}
    >
      <Path d="M184 44h-38v116a6 6 0 0 0 6 6h20c6.627 0 12-5.373 12-12zM46 44H8v110c0 6.627 5.373 12 12 12h20a6 6 0 0 0 6-6zM39.226 30.456c-8.033-6.752-20.018-5.714-26.77 2.319-6.752 8.032-5.714 20.017 2.319 26.77l76.078 63.949a8 8 0 0 0 10.295 0l76.078-63.95c8.032-6.752 9.07-18.737 2.318-26.77-6.752-8.032-18.737-9.07-26.769-2.318L96 78.18z" />
    </GlyphSvg>
  );
}
