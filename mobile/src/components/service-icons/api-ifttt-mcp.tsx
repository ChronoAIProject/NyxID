import { IftttGlyph } from "./_shared";

export default function ApiIftttMcpIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return <IftttGlyph data-slug="api-ifttt-mcp" size={size} color={color} />;
}
