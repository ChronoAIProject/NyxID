// Lark Bot uses the plain Lark mark (see api-lark.tsx).
import { LarkFamilyGlyph } from "./_shared";

export default function ApiLarkBotIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return (
    <LarkFamilyGlyph
      variant="solid"
      data-slug="api-lark-bot"
      size={size}
      color={color}
    />
  );
}
