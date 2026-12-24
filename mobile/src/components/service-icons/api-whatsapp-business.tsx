// The WhatsApp Business Platform (Meta Cloud API) uses the plain WhatsApp mark.
import { WhatsappGlyph } from "./_shared";

export default function ApiWhatsappBusinessIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return (
    <WhatsappGlyph
      data-slug="api-whatsapp-business"
      size={size}
      color={color}
    />
  );
}
