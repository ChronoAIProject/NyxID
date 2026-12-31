import { useState } from "react";
import { ServiceIcon, type ServiceIconSize } from "@/components/service-icon";
import { cn } from "@/lib/utils";
import { bareSlug, brandFor } from "./brand-marks";

/** Same scale as `ServiceIcon`, so a brand mark and a catalogue glyph swap in place. */
const SIZE_CLASS: Readonly<Record<ServiceIconSize, string>> = {
  "2xs": "h-3.5 w-3.5",
  xs: "h-4 w-4",
  sm: "h-5 w-5",
  md: "h-6 w-6",
  lg: "h-8 w-8",
  xl: "h-9 w-9",
};

/** Keeps the box size: the mark shrinks inside the plate. */
const PLATE = "dark:rounded-[18%] dark:bg-white dark:p-0.5";

/**
 * A service's icon in the assistant, in its own colours (DESIGN.md "Assistant
 * workspace pages"). Plugins and the rest of the app use the one-colour
 * `ServiceIcon`, which also stands in here for a service without a brand mark
 * and for a mark that does not load.
 * The brand mark wins over an icon URL, because that URL is usually the
 * catalogue's own logo, which the shared icon greys out.
 */
export function BrandIcon({
  slug,
  iconUrl,
  size = "sm",
  className,
}: {
  readonly slug?: string | null;
  readonly iconUrl?: string | null;
  readonly size?: ServiceIconSize;
  readonly className?: string;
}) {
  const [failedFile, setFailedFile] = useState<string | null>(null);
  const brand = slug ? brandFor(slug) : undefined;
  if (!brand || brand.file === failedFile) {
    // The glyph registry knows a branded service by its bare slug, but not by stacked prefixes.
    return <ServiceIcon slug={brand && slug ? bareSlug(slug) : slug} iconUrl={iconUrl} size={size} className={className} />;
  }
  return (
    <img
      loading="lazy"
      decoding="async"
      src={`/assistant/brands/${brand.file}.svg`}
      alt=""
      aria-hidden="true"
      draggable={false}
      data-brand-icon={brand.file}
      onError={() => setFailedFile(brand.file)}
      className={cn(SIZE_CLASS[size], "shrink-0 object-contain", brand.mono && "dark:invert", brand.plate && PLATE, className)}
    />
  );
}
