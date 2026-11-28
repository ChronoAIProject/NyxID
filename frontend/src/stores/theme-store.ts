/**
 * Display preferences — theme mode, text size, density, motion and custom
 * colors (Settings → Display).
 *
 * Persisted to localStorage, so preferences are per browser (mirrors
 * `consent-store`). The live OS color preference is re-derived on each boot
 * and kept current via a `matchMedia` listener, so a stale persisted value can
 * never override the real system setting. Every persisted field is validated
 * on load; anything unexpected falls back to the default.
 *
 * Applied by `useApplyTheme` in `hooks/use-theme.ts`, mounted by every themed
 * layout; landing/blog never carry a theme class and stay on the defaults.
 */

import { create } from "zustand";
import { persist } from "zustand/middleware";
import {
  EMPTY_CUSTOM_COLORS,
  isHexColor,
  sanitizeCustomColors,
  type ColorKey,
  type ColorMode,
  type CustomColors,
} from "@/lib/theme-colors";

export type ThemeMode = "system" | "light" | "dark";
export type ResolvedTheme = "light" | "dark";

/**
 * Text and spacing multipliers. Text scales the root font size; spacing
 * scales the 4px Tailwind spacing step. Both preferences are independent.
 */
export const DISPLAY_SCALE_MIN = 0.5;
export const DISPLAY_SCALE_MAX = 2;
export const DISPLAY_SCALE_STEP = 0.01;
export const DISPLAY_SCALE_DEFAULT = 1;
/** New 1× uses the former 0.85× reading size on every themed surface. */
export const DISPLAY_TEXT_BASE = 0.85;
/** The assistant is drawn at full size: 1× renders its type scale at the px in DESIGN.md. */
export const ASSISTANT_TEXT_BASE = 1;

function validDisplayScale(value: unknown, snap = true): number {
  if (
    typeof value !== "number" ||
    !Number.isFinite(value)
  ) {
    return DISPLAY_SCALE_DEFAULT;
  }
  const bounded = Math.min(DISPLAY_SCALE_MAX, Math.max(DISPLAY_SCALE_MIN, value));
  return snap ? Math.round(bounded / DISPLAY_SCALE_STEP) / (1 / DISPLAY_SCALE_STEP) : bounded;
}

/** `system` follows the OS reduced-motion setting; `reduce` always reduces. */
export type MotionPreference = "system" | "reduce";

/** Main dashboard sidebar behaviour (the assistant sidebar is always expanded). */
export type SidebarMode = "expanded" | "collapsed" | "hover";
export type SidebarId = "dashboard" | "assistant";

export const SIDEBAR_WIDTH = { min: 180, max: 360, default: 200 } as const;
/** The assistant sidebar opens at 240 px (DESIGN.md "Assistant redesign"). */
export const ASSISTANT_SIDEBAR_DEFAULT = 240;
export const CHAT_CONTENT_WIDTH = { min: 520, max: 1600, default: 758 } as const;
export const COMPOSER_MAX_HEIGHT = { min: 64, max: 1600, default: 92 } as const;

export function clampChatContentWidth(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.round(Math.min(CHAT_CONTENT_WIDTH.max, Math.max(CHAT_CONTENT_WIDTH.min, value)))
    : CHAT_CONTENT_WIDTH.default;
}

export function clampComposerMaxHeight(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.round(Math.min(COMPOSER_MAX_HEIGHT.max, Math.max(COMPOSER_MAX_HEIGHT.min, value)))
    : COMPOSER_MAX_HEIGHT.default;
}

export function clampSidebarWidth(width: number): number {
  return Math.round(Math.min(SIDEBAR_WIDTH.max, Math.max(SIDEBAR_WIDTH.min, width)));
}

function validSidebarWidth(value: unknown, fallback: number = SIDEBAR_WIDTH.default): number {
  return typeof value === "number" && Number.isFinite(value)
    ? clampSidebarWidth(value)
    : fallback;
}

/** Where the dashboard sidebar mode lived before it joined display settings. */
const LEGACY_SIDEBAR_MODE_KEY = "nyxid:sidebar-mode";
const SIDEBAR_MODES: readonly SidebarMode[] = ["expanded", "collapsed", "hover"];

function legacySidebarMode(): SidebarMode {
  try {
    const legacy = localStorage.getItem(LEGACY_SIDEBAR_MODE_KEY);
    return SIDEBAR_MODES.includes(legacy as SidebarMode) ? (legacy as SidebarMode) : "expanded";
  } catch {
    return "expanded";
  }
}

const THEME_MODES: readonly ThemeMode[] = ["system", "light", "dark"];
const MOTION_PREFERENCES: readonly MotionPreference[] = ["system", "reduce"];

function oneOf<T>(allowed: readonly T[], value: unknown, fallback: T): T {
  return allowed.includes(value as T) ? (value as T) : fallback;
}

/**
 * Collapse (mode, OS preference) into the concrete theme to render.
 * Pure + exported so it can be unit-tested without a DOM.
 */
export function resolveTheme(
  mode: ThemeMode,
  systemPrefersDark: boolean,
): ResolvedTheme {
  if (mode === "system") return systemPrefersDark ? "dark" : "light";
  return mode;
}

function getSystemPrefersDark(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    // Default to the product's native canvas (dark) when the OS can't be read.
    return true;
  }
  return window.matchMedia("(prefers-color-scheme: dark)").matches;
}

interface ThemeState {
  /** The user's chosen mode. `system` follows the OS. Persisted. */
  readonly mode: ThemeMode;
  readonly textScale: number;
  readonly density: number;
  readonly motion: MotionPreference;
  /** Per-theme color overrides (`#RRGGBB` only). Empty = shipped colors. */
  readonly customColors: CustomColors;
  readonly sidebarMode: SidebarMode;
  /** Expanded width in px of each desktop sidebar. */
  readonly sidebarWidths: Record<SidebarId, number>;
  readonly chatContentWidth: number;
  readonly composerMaxHeight: number;
  /** Live OS preference. Not persisted — re-derived each boot and on change. */
  readonly systemPrefersDark: boolean;
  /** Set an explicit mode (or `system`). */
  readonly setMode: (mode: ThemeMode) => void;
  /** Flip between explicit light/dark based on what's currently showing. */
  readonly toggle: () => void;
  readonly setTextScale: (textScale: number) => void;
  readonly setDensity: (density: number) => void;
  readonly setMotion: (motion: MotionPreference) => void;
  /** Override one color for one theme; non-hex values are ignored. */
  readonly setCustomColor: (mode: ColorMode, key: ColorKey, color: string) => void;
  /** Revert one color, or every color of a theme when `key` is omitted. */
  readonly resetCustomColors: (mode: ColorMode, key?: ColorKey) => void;
  readonly setSidebarMode: (mode: SidebarMode) => void;
  /** Clamped to `SIDEBAR_WIDTH`. */
  readonly setSidebarWidth: (sidebar: SidebarId, width: number) => void;
  readonly setChatContentWidth: (width: number) => void;
  readonly setComposerMaxHeight: (height: number) => void;
  /** Restore every display preference except the theme mode. */
  readonly resetDisplay: () => void;
}

const DISPLAY_DEFAULTS = {
  textScale: DISPLAY_SCALE_DEFAULT,
  density: DISPLAY_SCALE_DEFAULT,
  motion: "system",
  customColors: EMPTY_CUSTOM_COLORS,
  sidebarMode: "expanded",
  sidebarWidths: { dashboard: SIDEBAR_WIDTH.default, assistant: ASSISTANT_SIDEBAR_DEFAULT },
  chatContentWidth: CHAT_CONTENT_WIDTH.default,
  composerMaxHeight: COMPOSER_MAX_HEIGHT.default,
} as const satisfies Partial<ThemeState>;

export const useThemeStore = create<ThemeState>()(
  persist(
    (set, get) => ({
      mode: "system",
      ...DISPLAY_DEFAULTS,
      // Users without a persisted display state keep their pre-existing choice.
      sidebarMode: legacySidebarMode(),
      systemPrefersDark: getSystemPrefersDark(),
      setMode: (mode) => set({ mode }),
      setTextScale: (textScale) => set({ textScale: validDisplayScale(textScale) }),
      setDensity: (density) => set({ density: validDisplayScale(density) }),
      setMotion: (motion) => set({ motion }),
      setSidebarMode: (sidebarMode) => set({ sidebarMode }),
      setSidebarWidth: (sidebar, width) =>
        set({ sidebarWidths: { ...get().sidebarWidths, [sidebar]: clampSidebarWidth(width) } }),
      setChatContentWidth: (width) => set({ chatContentWidth: clampChatContentWidth(width) }),
      setComposerMaxHeight: (height) => set({ composerMaxHeight: clampComposerMaxHeight(height) }),
      setCustomColor: (mode, key, color) => {
        if (!isHexColor(color)) return;
        const { customColors } = get();
        set({
          customColors: {
            ...customColors,
            [mode]: { ...customColors[mode], [key]: color.toUpperCase() },
          },
        });
      },
      resetCustomColors: (mode, key) => {
        const { customColors } = get();
        const next = { ...customColors[mode] };
        if (key) delete next[key];
        set({ customColors: { ...customColors, [mode]: key ? next : {} } });
      },
      resetDisplay: () => set({ ...DISPLAY_DEFAULTS }),
      toggle: () => {
        const { mode, systemPrefersDark } = get();
        const current = resolveTheme(mode, systemPrefersDark);
        set({ mode: current === "dark" ? "light" : "dark" });
      },
    }),
    {
      name: "nyxid.theme",
      version: 2,
      migrate: (persisted) => {
        const p = (persisted ?? {}) as Record<string, unknown>;
        const old = p.textScale;
        return {
          ...p,
          // Default users adopt the smaller baseline; custom choices retain
          // their rendered size (within the slider bounds), without rounding.
          textScale: typeof old === "number" && Number.isFinite(old) && old !== 1
            ? validDisplayScale(old / DISPLAY_TEXT_BASE, false)
            : DISPLAY_SCALE_DEFAULT,
        };
      },
      // Persist only the user's intent; the OS preference is environmental.
      partialize: (s) => ({
        mode: s.mode,
        textScale: s.textScale,
        density: s.density,
        motion: s.motion,
        customColors: s.customColors,
        sidebarMode: s.sidebarMode,
        sidebarWidths: s.sidebarWidths,
        chatContentWidth: s.chatContentWidth,
        composerMaxHeight: s.composerMaxHeight,
      }),
      merge: (persisted, current) => {
        const p = (persisted ?? {}) as Record<string, unknown>;
        return {
          ...current,
          mode: oneOf(THEME_MODES, p.mode, current.mode),
          textScale: validDisplayScale(p.textScale, false),
          density: validDisplayScale(p.density),
          motion: oneOf(MOTION_PREFERENCES, p.motion, current.motion),
          customColors: sanitizeCustomColors(p.customColors),
          sidebarMode: oneOf(SIDEBAR_MODES, p.sidebarMode, current.sidebarMode),
          chatContentWidth: clampChatContentWidth(p.chatContentWidth),
          composerMaxHeight: clampComposerMaxHeight(p.composerMaxHeight),
          sidebarWidths: {
            dashboard: validSidebarWidth((p.sidebarWidths as Record<string, unknown> | undefined)?.dashboard),
            assistant: validSidebarWidth((p.sidebarWidths as Record<string, unknown> | undefined)?.assistant, ASSISTANT_SIDEBAR_DEFAULT),
          },
        };
      },
    },
  ),
);

// Keep `systemPrefersDark` in sync with the OS while the app is open, so
// `mode: "system"` reacts live to the user flipping their system theme.
if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
  const mq = window.matchMedia("(prefers-color-scheme: dark)");
  mq.addEventListener?.("change", (e) =>
    useThemeStore.setState({ systemPrefersDark: e.matches }),
  );
}
