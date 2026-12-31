import { IftttGlyph } from "./_shared";

export default function ApiIftttIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return <IftttGlyph data-slug="api-ifttt" size={size} color={color} />;
}
