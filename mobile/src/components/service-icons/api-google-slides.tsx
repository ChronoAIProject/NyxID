import { Path } from "react-native-svg";
import { GlyphSvg } from "./_shared";
// Google Slides mark: the outline of the full-colour one
// (frontend/public/assistant/brands/google-slides.svg), with the frame cut out.
export default function ApiGoogleSlidesIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return (
    <GlyphSvg
      viewBox="11.9 15 168.2 162"
      fill="currentColor"
      data-slug="api-google-slides"
      size={size}
      color={color}
    >
      <Path d="M12.591 63.318c-2.493-15.262 7.858-29.655 23.12-32.148l96.724-15.8c15.262-2.492 29.655 7.859 32.148 23.12V45H20zM179.315 128.679c2.493 15.262-7.858 29.655-23.12 32.148l-96.724 15.8c-15.262 2.493-29.655-7.858-32.148-23.12V147H172zM12 61.6c0-8.943 0-13.415 1.405-16.962a20 20 0 0 1 11.233-11.233C28.185 32 32.656 32 41.6 32h108.8c8.943 0 13.415 0 16.962 1.404a20 20 0 0 1 11.234 11.234C180 48.185 180 52.657 180 61.6v68.8c0 8.943 0 13.415-1.404 16.962a20 20 0 0 1-11.234 11.234C163.815 160 159.343 160 150.4 160H41.6c-8.943 0-13.415 0-16.963-1.404a20 20 0 0 1-11.232-11.234C12 143.815 12 139.343 12 130.4zM44 58a6 6 0 0 0-6 6v64a6 6 0 0 0 6 6h104a6 6 0 0 0 6-6V64a6 6 0 0 0-6-6zM50 70h92v52H50z" />
    </GlyphSvg>
  );
}
