// The WhatsApp Business Platform (Meta Cloud API) uses the plain WhatsApp mark.
import { WhatsappGlyph } from "./_shared";

export default function ApiWhatsappBusinessIcon({
  className,
}: {
  className?: string;
}) {
  return (
    <WhatsappGlyph
      data-slug="api-whatsapp-business"
      className={className}
    />
  );
}
