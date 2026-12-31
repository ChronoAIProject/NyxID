// Feishu Bot uses the plain Feishu mark (see api-feishu.tsx).
import { LarkFamilyGlyph } from "./_shared";

export default function ApiFeishuBotIcon({
  className,
}: {
  className?: string;
}) {
  return (
    <LarkFamilyGlyph
      variant="outline"
      data-slug="api-feishu-bot"
      className={className}
    />
  );
}
