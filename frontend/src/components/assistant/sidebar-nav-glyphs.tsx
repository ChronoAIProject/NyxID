import type { ReactNode } from "react";
import { cn } from "@/lib/utils";

/*
 * The assistant sidebar's icons (DESIGN.md "Assistant sidebar"). They hold still. Workspace icons
 * use a 1.6 px line; the shape marked `fill` takes a soft violet tint when the
 * row's page is open (set `--nav-glyph-fill` on the icon, see NAV_ICON).
 * Header icons use a 1.75 px line.
 */

interface GlyphProps {
  readonly className?: string;
}

type GlyphName = "home" | "automations" | "machines" | "workspaces" | "plugins" | "approvals" | "search" | "panel";

const FILL = { fill: "var(--nav-glyph-fill, none)" } as const;

function Glyph({
  name,
  className,
  strokeWidth,
  children,
}: GlyphProps & { readonly name: GlyphName; readonly strokeWidth: number; readonly children: ReactNode }) {
  return (
    // No data-ui-icon: the app-wide rule would size these from the text
    // (1.125em); the mockup gives them fixed sizes, set by each caller.
    <svg
      data-nav-glyph={name}
      aria-hidden="true"
      focusable="false"
      width={24}
      height={24}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={strokeWidth}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={cn("shrink-0", className)}
    >
      {children}
    </svg>
  );
}

const NAV_STROKE = 1.6;
const HEADER_STROKE = 1.75;

export function HomeGlyph({ className }: GlyphProps) {
  return (
    <Glyph name="home" className={className} strokeWidth={NAV_STROKE}>
      <path style={FILL} d="M4 10.4 12 4l8 6.4V18a2 2 0 0 1-2 2h-3.5v-5.5h-5V20H4z" />
    </Glyph>
  );
}

export function AutomationsGlyph({ className }: GlyphProps) {
  return (
    <Glyph name="automations" className={className} strokeWidth={NAV_STROKE}>
      <circle style={{ ...FILL, stroke: "none" }} cx="12" cy="12.3" r="7.6" />
      <path d="M19.8 12.3a7.8 7.8 0 1 1-2.3-5.5" />
      <path d="M19.9 3.9v3.6h-3.6" />
      <path d="M12 8.3v4.2l2.7 1.7" />
    </Glyph>
  );
}

export function WorkspacesGlyph({ className }: GlyphProps) {
  return (
    <Glyph name="workspaces" className={className} strokeWidth={NAV_STROKE}>
      <rect x="3" y="4" width="18" height="16" rx="3" style={FILL} />
      <path d="M8 9v6m4-6v3m4-3v5" />
    </Glyph>
  );
}

export function MachinesGlyph({ className }: GlyphProps) {
  return (
    <Glyph name="machines" className={className} strokeWidth={NAV_STROKE}>
      <path style={FILL} d="M3 4.5h15.5A2.5 2.5 0 0 1 21 7v7.5a2.5 2.5 0 0 1-2.5 2.5H3z" />
      <path d="m7 8.6 2.4 2.1L7 12.8M11.8 12.8h3.6M12 17v3.5M8.5 20.5h7" />
    </Glyph>
  );
}

export function PluginsGlyph({ className }: GlyphProps) {
  return (
    <Glyph name="plugins" className={className} strokeWidth={NAV_STROKE}>
      <path style={FILL} d="M5.5 8.5h13v3.2a6.5 6.5 0 0 1-13 0z" />
      <path d="M9.2 3.5v5M14.8 3.5v5M12 18.2v3" />
    </Glyph>
  );
}

export function ApprovalsGlyph({ className }: GlyphProps) {
  return (
    <Glyph name="approvals" className={className} strokeWidth={NAV_STROKE}>
      <path style={FILL} d="M4.5 4.5h12A3 3 0 0 1 19.5 7.5v4.2c0 4.3-3.1 7.8-7.5 9.3-4.4-1.5-7.5-5-7.5-9.3z" />
      <path d="m8.6 12.1 2.4 2.4 4.4-4.8" />
    </Glyph>
  );
}

export function SearchGlyph({ className }: GlyphProps) {
  return (
    <Glyph name="search" className={className} strokeWidth={HEADER_STROKE}>
      <circle cx="11" cy="11" r="7" />
      <path d="m20 20-3.5-3.5" />
    </Glyph>
  );
}

/** Hide and show sidebar share one plain panel icon, as in the mockup. */
export function PanelGlyph({ className }: GlyphProps) {
  return (
    <Glyph name="panel" className={className} strokeWidth={HEADER_STROKE}>
      <rect x="3" y="4" width="18" height="16" rx="2" />
      <path d="M9 4v16" />
    </Glyph>
  );
}
