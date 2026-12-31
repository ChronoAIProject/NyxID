// Feishu Bot uses the plain Feishu mark (see api-feishu.tsx).
import { LarkFamilyGlyph } from "./_shared";

export default function ApiFeishuBotIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return (
    <LarkFamilyGlyph
      variant="outline"
      data-slug="api-feishu-bot"
      size={size}
      color={color}
    />
  );
}
