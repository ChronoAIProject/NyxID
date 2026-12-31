import { Path } from "react-native-svg";
import { GlyphSvg } from "./_shared";
// Stripe's current mark: the outline of the full-colour one
// (frontend/public/assistant/brands/stripe.svg), with the panel cut out.
export default function ApiStripeIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return (
    <GlyphSvg
      viewBox="0 0 512 512"
      fill="currentColor"
      data-slug="api-stripe"
      size={size}
      color={color}
    >
      <Path d="M64 0h384a64 64 0 0 1 64 64v384a64 64 0 0 1-64 64H64a64 64 0 0 1-64-64V64A64 64 0 0 1 64 0zM120 392L392 334.317V120L120 178.357V392Z" />
    </GlyphSvg>
  );
}
