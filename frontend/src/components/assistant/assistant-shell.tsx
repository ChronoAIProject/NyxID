import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { AssistantAccountPanel } from "./assistant-account-panel";
import { useAssistantViewport } from "@/hooks/use-assistant-viewport";
import { useMediaQuery } from "@/hooks/use-media-query";
import { ThreadTitle } from "@/components/assistant/thread-title";
import {
  createContext, useCallback, useContext, useEffect, useLayoutEffect,
  useMemo, useRef, useState, useSyncExternalStore, type CSSProperties, type MouseEvent, type ReactNode,
} from "react";
import { getAssistantIdentityRevision, subscribeAssistantIdentity } from "@/lib/assistant/identity";
import { OverlayLayer } from "@/components/ui/overlay-layer";
import { ASSISTANT_OVERLAY_BASE } from "@/lib/overlay-layer";
import { Link, useRouter } from "@tanstack/react-router";
import { Menu, X } from "lucide-react";
import { NyxidIcon } from "@/components/brand/nyxid-icon";
import { SidebarRailContext } from "./sidebar-rail-context";
import { AssistantMobileThreadsContext, AssistantThreadsContext, AssistantThreadsSlotContext } from "./assistant-threads-context";
import "./assistant-navigation.css";
import { useAssistantLayoutStore } from "@/stores/assistant-layout-store";
import { NyxidLogo } from "@/components/brand/nyxid-logo";
import { requestHomeFocus } from "@/lib/assistant/composer-focus";
import { AssistantDrawerDismissContext } from "@/components/assistant/assistant-drawer-context";
import { useApplyTheme } from "@/hooks/use-theme";
import { useThemeStore } from "@/stores/theme-store";
import { useDocumentTitle } from "@/hooks/use-document-title";
import { SidebarResizeHandle } from "@/components/layout/sidebar-resize-handle";
import { useScrollFades } from "@/hooks/use-scroll-fades";
import { PageDither } from "./assistant-dither";
import { ChatContentLayout } from "./chat-content-layout";
import { OfflineBanner } from "./offline-banner";
import { ChatGripSlotContext } from "./chat-header-context";
import { AssistantSearchButton, AssistantSearchDialog } from "./assistant-search";
import { NotificationsBell } from "./notifications-bell";
import { PanelGlyph } from "./sidebar-nav-glyphs";
import { HeaderTooltipGroup, HeaderTooltips } from "./header-tooltips";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useAssistantSearchShortcut } from "@/hooks/use-assistant-search-shortcut";
import { CmaSessionObserver } from "./cma-session-card";
import { useMachinePaneStore } from "@/stores/machine-pane-store";
import type { CmaOperation } from "@/schemas/cma-operation";

interface AssistantShellProps {
  readonly title: string;
  readonly displayTitle?: string;
  readonly sidebar: ReactNode;
  readonly headerActions?: ReactNode;
  readonly onRenameTitle?: (title: string) => Promise<void>;
  readonly titleKey?: string;
  /** The content owns the visible title and rename control at every width. */
  readonly contentTitle?: boolean;
  /** Preview cards docked beside chat on wide screens. */
  readonly aside?: ReactNode;
  readonly cmaOperations?: readonly CmaOperation[];
  readonly cmaConversationId?: string;
  /** Share of the content area `aside` takes, in percent. */
  readonly asidePercent?: number;
  /** Set by dragging (or keying) the divider between the content and `aside`. */
  readonly onAsidePercentChange?: (percent: number) => void;
  /** Home draws its own, fuller dither and moving glow, so the slab leaves out its own. */
  readonly ownDither?: boolean;
  readonly children: ReactNode;
}

/** The logo asks Home for the caret, unless the click opens Home in another tab or window. */
function focusHome(event: MouseEvent) {
  if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  requestHomeFocus();
}

export function AssistantShell(props: AssistantShellProps) {
  useUiTranslation();
  return (
    <CmaSessionObserver operations={props.cmaOperations} conversationId={props.cmaConversationId}>
      {(cmaCards) => <AssistantShellLayout {...props} cmaCards={cmaCards} />}
    </CmaSessionObserver>
  );
}

function AssistantShellLayout({
  title,
  displayTitle,
  sidebar,
  headerActions,
  onRenameTitle,
  titleKey,
  contentTitle = false,
  aside,
  asidePercent,
  onAsidePercentChange,
  ownDither = false,
  children,
  cmaCards,
}: AssistantShellProps & { readonly cmaCards: ReactNode }) {
  useUiTranslation();
  const desktop = useMediaQuery("(min-width: 768px)");
  const wideScreen = useMediaQuery("(min-width: 1024px)");
  const savedPreviewPercent = useMachinePaneStore((state) => state.percent);
  const setPreviewPercent = useMachinePaneStore((state) => state.setPercent);
  const hasPreview = Boolean(aside || (wideScreen && cmaCards));
  const shellTitle = useMemo(() => contentTitle ? null : onRenameTitle ? (
    <ThreadTitle key={titleKey} title={title} displayTitle={displayTitle} onRename={onRenameTitle} heading />
  ) : <h1 className="truncate type-card-title text-foreground" title={title}>{displayTitle ?? title}</h1>,
  [contentTitle, onRenameTitle, titleKey, title, displayTitle]);
  const [gripSlot, setGripSlot] = useState<HTMLDivElement | null>(null);
  const [asidePreview, setAsidePreview] = useState<number | null>(null);
  const shownAsidePercent = asidePreview ?? asidePercent ?? savedPreviewPercent;
  const asideWidth = `${shownAsidePercent}%`;
  useDocumentTitle(`nyxid - ${title}`);
  const setChrome = useContext(AssistantChromeContext);
  useLayoutEffect(() => {
    // A lazy route can suspend between pages. Keep the previous controls
    // mounted until their replacements commit in this account's frame.
    setChrome?.({ sidebar, headerActions, shellTitle });
  }, [setChrome, sidebar, headerActions, shellTitle]);

  const slab = (
    <div className="relative flex min-h-0 min-w-0 flex-1 md:mt-2.5 md:mb-2">
      {/* The slab clips the night glow and the page's dither: the sidebar and
          the gaps around the slab stay flat. */}
      <main className="relative isolate flex min-w-0 flex-1 overflow-hidden bg-background md:rounded-l-[18px] md:border md:border-r-0 md:border-line md:bg-slab">
        <div aria-hidden="true" data-home={ownDither ? "" : undefined} className="assistant-sky" />
        {ownDither ? null : <PageDither />}
        <div className="flex h-full min-w-0 flex-1 flex-col overflow-hidden">
          {desktop && shellTitle ? <div className="shrink-0 px-6 pt-3 pb-2">{shellTitle}</div> : null}
          {!wideScreen && cmaCards ? (
            <div className="mx-3 my-3 max-h-[min(40dvh,50%)] min-h-0 shrink-0 overflow-y-auto">{cmaCards}</div>
          ) : null}
          <div className="min-h-0 flex-1">
            <ChatGripSlotContext value={gripSlot}>
              <ChatContentLayout>{children}</ChatContentLayout>
            </ChatGripSlotContext>
          </div>
        </div>
        {hasPreview ? (
          // One shared stack for machine, CMA, and other preview cards.
          <aside
            aria-label={translateUi("Preview")}
            className="hidden h-full shrink-0 lg:block"
            style={{ width: asideWidth }}
          >
            <div className="assistant-scrollbar h-full space-y-3 overflow-y-auto overscroll-contain py-3 pl-3">
              {aside}
              {wideScreen ? cmaCards : null}
            </div>
          </aside>
        ) : null}
      </main>
      {hasPreview ? (
        <AsideDivider
          percent={shownAsidePercent}
          onPreview={setAsidePreview}
          onChange={onAsidePercentChange ?? setPreviewPercent}
        />
      ) : null}
      {/* Unclipped layer over the chat column for the chat width grips,
          whose tabs stand in the gap above the slab. */}
      <div
        ref={setGripSlot}
        className="pointer-events-none absolute inset-y-0 left-0 right-0 lg:right-[var(--assistant-aside-width,0px)]"
        style={{ "--assistant-aside-width": hasPreview ? asideWidth : "0px" } as CSSProperties}
      />
    </div>
  );
  return setChrome ? slab : (
    <AssistantFrame sidebar={sidebar} headerActions={headerActions} shellTitle={shellTitle}>
      {slab}
    </AssistantFrame>
  );
}

interface AssistantChrome {
  sidebar: ReactNode;
  headerActions?: ReactNode;
  shellTitle: ReactNode;
}

const AssistantChromeContext = createContext<((chrome: AssistantChrome) => void) | null>(null);

// Route-specific controls change in place. The frame keeps its theme and
// navigation mounted while the outlet switches between workspace and chat.
export function AssistantRouteLayout({ children }: { readonly children: ReactNode }) {
  const account = useSyncExternalStore(subscribeAssistantIdentity, getAssistantIdentityRevision);
  return <AccountFrame key={account}>{children}</AccountFrame>;
}

function AccountFrame({ children }: { readonly children: ReactNode }) {
  const [chrome, setChrome] = useState<AssistantChrome | null>(null);
  return (
    <AssistantChromeContext value={setChrome}>
      <AssistantFrame sidebar={chrome?.sidebar} headerActions={chrome?.headerActions} shellTitle={chrome?.shellTitle}>
        {children}
      </AssistantFrame>
    </AssistantChromeContext>
  );
}

function AssistantFrame({ sidebar, headerActions, shellTitle, children }: AssistantChrome & { children: ReactNode }) {
  useUiTranslation();
  const desktop = useMediaQuery("(min-width: 768px)");
  const [mobileSidebarOpen, setMobileSidebarOpen] = useState(false);
  const [threadsSlot, setThreadsSlot] = useState<HTMLElement | null>(null);
  const viewportRef = useAssistantViewport();
  useScrollFades(viewportRef);
  const savedSidebarWidth = useThemeStore((s) => s.sidebarWidths.assistant);
  const [previewWidth, setPreviewWidth] = useState<number | null>(null);
  const sidebarWidth = previewWidth ?? savedSidebarWidth;
  const dismissDrawer = useCallback(() => setMobileSidebarOpen(false), []);
  const [searchOpen, setSearchOpen] = useState(false);
  const sidebarHidden = useAssistantLayoutStore((state) => state.sidebarHidden);
  const setSidebarHidden = useAssistantLayoutStore((state) => state.setSidebarHidden);
  const openSearch = useCallback(() => setSearchOpen(true), []);
  useAssistantSearchShortcut(openSearch);
  const router = useRouter();
  useEffect(
    () =>
      router.subscribe("onResolved", ({ fromLocation, toLocation }) => {
        if (
          fromLocation?.pathname !== toLocation.pathname ||
          fromLocation?.searchStr !== toLocation.searchStr
        ) {
          dismissDrawer();
        }
      }),
    [router, dismissDrawer],
  );
  useApplyTheme("assistant");

  useEffect(() => {
    if (!mobileSidebarOpen) return;
    function closeOnEscape(event: KeyboardEvent) {
      // Radix layers opened inside the drawer (the row menu, its delete
      // confirmation) handle Escape on `document` in the capture phase and
      // preventDefault, well before this window-level listener. Escape must
      // dismiss the innermost layer only -- taking the drawer down with it
      // would unmount that layer's anchor and skip a whole step of the way
      // back in one keypress.
      if (event.defaultPrevented) return;
      if (event.key === "Escape") setMobileSidebarOpen(false);
    }
    window.addEventListener("keydown", closeOnEscape);
    return () => window.removeEventListener("keydown", closeOnEscape);
  }, [mobileSidebarOpen]);

  return (
    <AssistantThreadsContext value={threadsSlot}>
    <AssistantThreadsSlotContext value={setThreadsSlot}>
    <AssistantDrawerDismissContext value={dismissDrawer}>
      <OverlayLayer layer={ASSISTANT_OVERLAY_BASE}>
        <div
          ref={viewportRef}
          // Desktop: the window is the sidebar's surface and the content
          // area sits on it as one rounded slab, with no divider lines.
          className="fixed inset-x-0 top-0 flex h-dvh flex-col overflow-hidden overscroll-none bg-background"
          style={{
            paddingTop: "var(--sat)",
            paddingLeft: "var(--sal)",
            paddingRight: "var(--sar)",
          }}
        >
          <OfflineBanner />
          {/* Mobile only: the drawer opener. On desktop the sidebar column
              carries the brand and there is no top row. */}
          <header className="flex min-h-[max(3.25rem,calc(1.5rem+var(--spacing)*6))] shrink-0 flex-wrap items-center justify-between gap-2 px-3 py-1 sm:px-4 md:hidden">
            <div className="min-w-0 flex-1 truncate text-14 text-muted-foreground">
              {!desktop ? shellTitle : null}
            </div>
            <HeaderTooltips>
            <div data-header-actions="" className="-ml-1.5 flex shrink-0 flex-nowrap items-center gap-1">
              <button
                type="button"
                onClick={() => setMobileSidebarOpen(true)}
                className="flex shrink-0 items-center justify-center rounded-lg border border-hairline text-text-tertiary"
                aria-label={translateUi("Open chats")}
                data-icon-button=""
                data-tour="workspace-menu"
                data-assistant-account-fallback="drawer"
              >
                <Menu className="h-4 w-4" />
              </button>
              {!desktop ? headerActions : null}
              <NotificationsBell />
              <AssistantSearchButton onOpen={openSearch} />
            </div>
            </HeaderTooltips>
          </header>

          <div className="relative z-[1] flex min-h-0 flex-1 overflow-hidden">
            {sidebarHidden ? (
              // Hidden sidebar: a slim rail with home, the sidebar toggle and
              // search, then the sidebar itself drawn as icons and avatars.
              <aside data-tour="sidebar" className="hidden w-max shrink-0 isolate flex-col items-center bg-sidebar px-2 md:flex">
                <div className="flex shrink-0 flex-col items-center gap-1 pt-2.5 pb-1">
                  <Link
                    to="/assistant"
                    search={{}}
                    aria-label={translateUi("Assistant home")}
                    onClick={focusHome}
                    className="mb-1 flex h-8 w-8 items-center justify-center rounded-lg hover:bg-overlay"
                  >
                    <NyxidIcon className="h-5 w-5" />
                  </Link>
                  <HeaderTooltips>
                  <div data-header-actions="" className="flex shrink-0 flex-col flex-nowrap items-center gap-1">
                    <SidebarToggle hidden onToggle={() => setSidebarHidden(false)} />
                    <NotificationsBell />
                    <AssistantSearchButton onOpen={openSearch} />
                    {desktop ? headerActions : null}
                  </div>
                  </HeaderTooltips>
                </div>
                <SidebarRailContext value>
                  <div className="min-h-0 w-full flex-1">{sidebar}</div>
                </SidebarRailContext>
              </aside>
            ) : (
              <aside
                data-tour="sidebar"
                // Above the slab, whose edge the resize handle reaches over.
                className="relative z-[1] hidden isolate shrink-0 flex-col bg-sidebar md:flex"
                style={{ width: sidebarWidth, "--assistant-sidebar-width": `${sidebarWidth}px` } as CSSProperties}
              >
                <div className="flex shrink-0 flex-wrap items-center justify-between gap-1.5 pt-4 pr-4 pb-2.5 pl-5">
                  <Link
                    to="/assistant"
                    search={{}}
                    aria-label={translateUi("Assistant home")}
                    onClick={focusHome}
                    className="mr-auto flex items-center gap-1.5 rounded-lg type-assistant-logo text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep"
                  >
                    <NyxidIcon className="h-[22px] w-[22px]" />
                    <span aria-hidden="true">NyxID</span>
                  </Link>
                  <HeaderTooltips>
                  <div data-header-actions="" className="-ml-1.5 flex shrink-0 flex-nowrap items-center gap-1">
                    {desktop ? headerActions : null}
                    <NotificationsBell />
                    <AssistantSearchButton onOpen={openSearch} />
                    <SidebarToggle hidden={false} onToggle={() => setSidebarHidden(true)} />
                  </div>
                  </HeaderTooltips>
                </div>
                <div className="min-h-0 flex-1 overflow-hidden">{sidebar}</div>
                <SidebarResizeHandle
                  sidebar="assistant"
                  label={translateUi("Resize sidebar")}
                  onPreview={setPreviewWidth}
                />
              </aside>
            )}
            {children}
          </div>

          {mobileSidebarOpen && (
            <div className="fixed inset-0 z-[80] flex md:hidden">
              <button
                type="button"
                className="absolute inset-0 bg-background/80 backdrop-blur-sm"
                onClick={() => setMobileSidebarOpen(false)}
                aria-label={translateUi("Close chats")}
              />
              <aside
                data-tour="sidebar"
                className="relative flex h-full w-full flex-col bg-sidebar"
                style={{
                  paddingTop: "var(--sat)",
                  paddingBottom: "var(--sab)",
                  paddingLeft: "var(--sal)",
                  paddingRight: "var(--sar)",
                  "--assistant-sidebar-width": "calc(100vw - var(--sal) - var(--sar))",
                } as CSSProperties}
              >
                <div className="flex min-h-[max(3.25rem,calc(1.5rem+var(--spacing)*6))] shrink-0 flex-wrap items-center justify-between gap-1 border-b border-border/60 px-4 py-1">
                  <NyxidLogo className="mr-auto h-5 w-auto" />
                  <HeaderTooltips>
                  <div data-header-actions="" className="-ml-1.5 flex shrink-0 flex-nowrap items-center gap-1">
                    <NotificationsBell />
                    <AssistantSearchButton onOpen={openSearch} />
                    <button
                      type="button"
                      onClick={() => setMobileSidebarOpen(false)}
                      className="flex items-center justify-center rounded-lg text-text-tertiary"
                      aria-label={translateUi("Close chats")}
                      data-icon-button=""
                    >
                      <X className="h-4 w-4" />
                    </button>
                  </div>
                  </HeaderTooltips>
                </div>
                <div
                  className="min-h-0 flex-1"
                  onClick={(event) => {
                    const target = event.target as HTMLElement;
                    // React bubbles clicks from portaled layers (dialogs and menus
                    // opened from the drawer) through here; those are not drawer
                    // navigation, and closing would unmount them mid-action (a
                    // dialog's submit would never fire).
                    if (!event.currentTarget.contains(target)) return;
                    // Menu triggers open something anchored inside the drawer --
                    // closing it would unmount the anchor out from under them.
                    if (target.closest("[data-keep-drawer-open]")) return;
                    if (target.closest("a,button")) {
                      setMobileSidebarOpen(false);
                    }
                  }}
                >
                  <AssistantMobileThreadsContext value>{sidebar}</AssistantMobileThreadsContext>
                </div>
              </aside>
            </div>
          )}
        </div>
        <AssistantSearchDialog open={searchOpen} onOpenChange={setSearchOpen} />
        <AssistantAccountPanel />
      </OverlayLayer>
    </AssistantDrawerDismissContext>
    </AssistantThreadsSlotContext>
    </AssistantThreadsContext>
  );
}

/** Preview column bounds while dragging, mirrored from the store's clamp. */
const ASIDE_MIN = 25;
const ASIDE_MAX = 75;
const ASIDE_DEFAULT = 50;

/**
 * The divider between the chat and the docked column: drag (or arrow keys)
 * moves the split, double-click resets it. Its tab rises into the gap above
 * the slab like the chat width grips.
 */
function AsideDivider({
  percent,
  onPreview,
  onChange,
}: {
  readonly percent: number;
  readonly onPreview: (percent: number | null) => void;
  readonly onChange: (percent: number) => void;
}) {
  useUiTranslation();
  const drag = useRef<{ pointer: number; rect: DOMRect; current: number } | null>(null);
  const clamp = (value: number) => Math.round(Math.min(ASIDE_MAX, Math.max(ASIDE_MIN, value)));
  function cancel() {
    drag.current = null;
    onPreview(null);
  }
  return (
    <div
      role="separator"
      aria-label={translateUi("Resize preview column")}
      aria-orientation="vertical"
      aria-valuemin={ASIDE_MIN}
      aria-valuemax={ASIDE_MAX}
      aria-valuenow={percent}
      aria-valuetext={translateUi("Preview column {{percent}}%", { percent })}
      tabIndex={0}
      title={translateUi("Drag to resize · double-click to reset")}
      className="group pointer-events-none absolute -top-3 bottom-0 z-40 hidden w-5 translate-x-1/2 touch-none outline-none lg:block"
      style={{ right: `${percent}%` }}
      onPointerDown={(event) => {
        const wrapper = event.currentTarget.parentElement;
        if (event.button !== 0 || drag.current || !wrapper) return;
        event.preventDefault();
        event.currentTarget.setPointerCapture(event.pointerId);
        drag.current = { pointer: event.pointerId, rect: wrapper.getBoundingClientRect(), current: percent };
        onPreview(percent);
      }}
      onPointerMove={(event) => {
        const start = drag.current;
        if (!start || start.pointer !== event.pointerId) return;
        start.current = clamp(((start.rect.right - event.clientX) / start.rect.width) * 100);
        onPreview(start.current);
      }}
      onPointerUp={(event) => {
        if (drag.current?.pointer !== event.pointerId) return;
        onChange(drag.current.current);
        cancel();
      }}
      onPointerCancel={cancel}
      onLostPointerCapture={cancel}
      onDoubleClick={() => onChange(ASIDE_DEFAULT)}
      onKeyDown={(event) => {
        if (event.key === "Escape") { cancel(); return; }
        // The divider moves with the arrow; the preview column grows leftwards.
        const delta = { ArrowLeft: 2, ArrowRight: -2 }[event.key];
        if (delta !== undefined) {
          event.preventDefault();
          onChange(clamp(percent + delta));
        } else if (event.key === "Home" || event.key === "End") {
          event.preventDefault();
          onChange(event.key === "Home" ? ASIDE_MAX : ASIDE_MIN);
        }
      }}
    >
      {/* Grabbed by its tab or along the preview's padding, never over the chat's scrollbar. */}
      <span aria-hidden="true" className="pointer-events-auto absolute inset-x-0 top-0 h-4 cursor-col-resize" />
      <span aria-hidden="true" className="pointer-events-auto absolute top-4 right-0 bottom-0 left-1/2 cursor-col-resize" />
      <span
        aria-hidden="true"
        data-aside-divider-grip=""
        className="pointer-events-none absolute top-1 left-1/2 flex h-3 w-5 -translate-x-1/2 items-center justify-center rounded-t-[5px] bg-background text-text-tertiary transition-colors group-hover:text-foreground group-focus-visible:text-foreground motion-reduce:transition-none"
      >
        <svg viewBox="0 0 12 8" className="h-2 w-3 fill-current">
          <path d="M0 4 4 1v6Zm12 0L8 1v6ZM5.5 0h1v8h-1Z" />
        </svg>
      </span>
      <span
        aria-hidden="true"
        className="pointer-events-none absolute top-3 bottom-0 left-1/2 w-px -translate-x-1/2 bg-input-focus opacity-0 transition-opacity duration-150 group-hover:opacity-100 group-focus-visible:opacity-100 group-active:opacity-100 motion-reduce:transition-none"
      />
    </div>
  );
}

function SidebarToggle({ hidden, onToggle }: { readonly hidden: boolean; readonly onToggle: () => void }) {
  useUiTranslation();
  const label = hidden ? translateUi("Show sidebar") : translateUi("Hide sidebar");
  return (
    <HeaderTooltipGroup>
    <Tooltip>
      <TooltipTrigger asChild>
        <button
          type="button"
          onClick={onToggle}
          aria-label={label}
          data-icon-button=""
          className="flex shrink-0 items-center justify-center rounded-lg text-text-tertiary transition-[color,background-color,transform,translate,scale] duration-150 ease-out-strong hover:bg-overlay hover:text-foreground active:scale-[0.97] active:duration-100 focus-visible:outline-2 focus-visible:outline-ring"
        >
          <PanelGlyph className="h-4 w-4" />
        </button>
      </TooltipTrigger>
      <TooltipContent side="bottom" sideOffset={6}>{label}</TooltipContent>
    </Tooltip>
    </HeaderTooltipGroup>
  );
}
