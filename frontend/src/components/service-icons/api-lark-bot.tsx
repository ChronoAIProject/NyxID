// Lark Bot uses the plain Lark mark (see api-lark.tsx).
import { LarkFamilyGlyph } from "./_shared";

export default function ApiLarkBotIcon({
  className,
}: {
  className?: string;
}) {
  return (
    <LarkFamilyGlyph
      variant="solid"
      data-slug="api-lark-bot"
      className={className}
    />
  );
}
