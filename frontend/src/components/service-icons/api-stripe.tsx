// Stripe's current mark: the outline of the full-colour one
// (public/assistant/brands/stripe.svg), with the panel cut out.
export default function ApiStripeIcon({
  className,
}: {
  className?: string;
}) {
  return (
    <svg
      viewBox="0 0 512 512"
      fill="currentColor"
      aria-hidden="true"
      data-slug="api-stripe"
      className={className}
    >
      <path d="M64 0h384a64 64 0 0 1 64 64v384a64 64 0 0 1-64 64H64a64 64 0 0 1-64-64V64A64 64 0 0 1 64 0zM120 392L392 334.317V120L120 178.357V392Z" />
    </svg>
  );
}
