import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useContext, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { CHAT_CONTENT_WIDTH, clampChatContentWidth, useThemeStore } from "@/stores/theme-store";
import { cn } from "@/lib/utils";
import { ChatGripSlotContext, ChatHeaderAnimateContext, ChatHeaderCompactContext } from "./chat-header-context";

/**
 * The Assistant's content column (DESIGN.md "Assistant shell"). Home, chats,
 * crews and workspace pages read one saved width here, and two grips change
 * it. A narrow window shows less than the saved width without replacing it.
 */
export function ChatContentLayout({ children, resizable = true }: { readonly children: ReactNode; readonly resizable?: boolean }) {
  useUiTranslation();
  const savedWidth = useThemeStore((state) => state.chatContentWidth);
  const setWidth = useThemeStore((state) => state.setChatContentWidth);
  const [preview, setPreview] = useState<number | null>(null);
  const [available, setAvailable] = useState<number>(CHAT_CONTENT_WIDTH.max);
  const [scrollbar, setScrollbar] = useState(0);
  const [composerInset, setComposerInset] = useState<number | null>(null);
  const [headerCompact, setHeaderCompact] = useState(false);
  const [headerAnimate, setHeaderAnimate] = useState(true);
  const gripSlot = useContext(ChatGripSlotContext);
  const compactRef = useRef(false);
  const headerAnchor = useRef<{ element: HTMLElement; scrollTop: number; viewportTop: number } | null>(null);
  const root = useRef<HTMLDivElement>(null);
  const bounds = useRef<HTMLDivElement>(null);
  const drag = useRef<{ pointer: number; x: number; width: number; current: number } | null>(null);
  const width = preview ?? savedWidth;
  const maximum = Math.max(CHAT_CONTENT_WIDTH.min, Math.min(CHAT_CONTENT_WIDTH.max, available));
  const visibleWidth = Math.min(width, maximum);

  useLayoutEffect(() => {
    const element = root.current;
    const boundary = resizable ? bounds.current : element;
    if (!element || !boundary || typeof ResizeObserver === "undefined") return;
    let transcript: HTMLElement | null = null;
    let composer: HTMLElement | null = null;
    function updateHeader() {
      const panels = element!.querySelector<HTMLElement>("[data-chat-thread-panels]");
      if (!transcript || !panels || headerAnchor.current) return;
      const next = compactRef.current
        ? transcript.scrollTop > 24
        : transcript.scrollTop > Math.max(160, panels.offsetHeight + 96);
      if (next === compactRef.current) return;
      headerAnchor.current = { element: transcript, scrollTop: transcript.scrollTop, viewportTop: transcript.getBoundingClientRect().top };
      compactRef.current = next;
      setHeaderAnimate(transcript.scrollHeight - transcript.clientHeight - transcript.scrollTop > 1);
      setHeaderCompact(next);
    }
    function scroll(event: Event) {
      if (event.target === transcript) updateHeader();
    }
    let measurementFrame = 0;
    const measure = () => {
      measurementFrame = 0;
      setAvailable(boundary.clientWidth);
      setScrollbar(transcript ? transcript.offsetWidth - transcript.clientWidth : 0);
      setComposerInset(composer ? Math.max(0, element.getBoundingClientRect().bottom - composer.getBoundingClientRect().top) : null);
      updateHeader();
    };
    const observer = new ResizeObserver(() => {
      if (!measurementFrame) measurementFrame = requestAnimationFrame(measure);
    });
    function findTranscript() {
      // A dock holds the composer and anything stacked on it (a failure
      // notice); its top is where the transcript's overlays must stop.
      const nextComposer = element!.querySelector<HTMLElement>("[data-composer-dock]")
        ?? element!.querySelector<HTMLElement>("[data-composer-surface], [data-composer-band]:not(:has([data-composer-surface]))");
      if (nextComposer !== composer) {
        if (composer) observer.unobserve(composer);
        composer = nextComposer;
        if (composer) observer.observe(composer);
        else setComposerInset(null);
      }
      const next = element!.querySelector<HTMLElement>("[data-chat-transcript], [data-content-scroll]");
      if (next === transcript) return;
      if (transcript) observer.unobserve(transcript);
      transcript = next;
      if (transcript) observer.observe(transcript);
      else setScrollbar(0);
    }
    const mutations = new MutationObserver(() => {
      if (!transcript || !element.contains(transcript) || !composer || !element.contains(composer)) findTranscript();
    });
    mutations.observe(element, { childList: true, subtree: true });
    element.addEventListener("scroll", scroll, { capture: true, passive: true });
    observer.observe(boundary);
    findTranscript();
    return () => {
      cancelAnimationFrame(measurementFrame);
      observer.disconnect();
      mutations.disconnect();
      element.removeEventListener("scroll", scroll, true);
    };
    // The grips (and the bounds they measure) move when the shell's grip slot mounts.
  }, [gripSlot, resizable]);

  useLayoutEffect(() => {
    const anchor = headerAnchor.current;
    headerAnchor.current = null;
    if (!anchor || !root.current?.contains(anchor.element)) return;
    // Removing the header moves the viewport's top. Offset the scroll by that
    // same amount so the text being read stays at its screen position.
    const shift = anchor.element.getBoundingClientRect().top - anchor.viewportTop;
    anchor.element.scrollTop = !headerCompact && anchor.scrollTop <= 1
      ? 0
      : anchor.scrollTop + shift;
  }, [headerCompact]);

  function cancel() {
    drag.current = null;
    setPreview(null);
  }
  function bound(value: number) {
    return Math.min(maximum, clampChatContentWidth(value));
  }
  /** Saves a width the person chose; one that changes nothing on screen keeps a wider saved width. */
  function save(value: number) {
    if (value !== visibleWidth) setWidth(value);
  }

  const layoutVars = {
    "--chat-content-width": `${width}px`,
    "--assistant-scrollbar-width": `${scrollbar}px`,
    "--assistant-content-inset": "calc(var(--assistant-scrollbar-width) + var(--chat-index-width, 0px))",
  } as CSSProperties;
  const grips = (
    <div className="group/edge pointer-events-none absolute inset-0" style={layoutVars}>
      {/* Hovering the slab's top edge reveals the left tab too. */}
      <div
        aria-hidden="true"
        data-chat-width-edge=""
        className={cn("pointer-events-auto absolute inset-x-0 top-0 hidden h-2 md:block", available < CHAT_CONTENT_WIDTH.min && "md:hidden")}
      />
      <div ref={bounds} className="pointer-events-none absolute inset-y-0 left-4 right-[calc(var(--spacing)*4+var(--assistant-content-inset))] sm:left-6 sm:right-[calc(var(--spacing)*6+var(--assistant-content-inset))] md:left-10 md:right-[calc(var(--spacing)*10+var(--assistant-content-inset))]">
        <div className="relative mx-auto h-full w-full max-w-[var(--chat-content-width)]">
          {(["left", "right"] as const).map((side) => (
            <div
              key={side}
              className={cn(
                "group absolute -top-3 bottom-4 z-40 hidden w-5 md:block",
                side === "left" ? "-left-2.5" : "-right-2.5",
                side === "left" && preview === null && "opacity-0 transition-opacity duration-150 group-hover/edge:opacity-100 group-focus-within/edge:opacity-100 motion-reduce:transition-none",
                available < CHAT_CONTENT_WIDTH.min && "md:hidden",
              )}
            >
              <div
                role="separator"
                aria-label={side === "left" ? translateUi("Resize content from left") : translateUi("Resize content from right")}
                aria-orientation="vertical"
                aria-valuemin={CHAT_CONTENT_WIDTH.min}
                aria-valuemax={maximum}
                aria-valuenow={visibleWidth}
                aria-valuetext={`${visibleWidth} pixels`}
                tabIndex={0}
                title={translateUi("Drag to resize content · double-click to reset")}
                className="pointer-events-auto relative h-8 w-full touch-none cursor-col-resize outline-none"
                onPointerDown={(event) => {
                  if (event.button !== 0 || drag.current) return;
                  event.preventDefault();
                  event.currentTarget.setPointerCapture(event.pointerId);
                  drag.current = { pointer: event.pointerId, x: event.clientX, width: visibleWidth, current: visibleWidth };
                  setPreview(visibleWidth);
                }}
                onPointerMove={(event) => {
                  const start = drag.current;
                  if (!start || start.pointer !== event.pointerId) return;
                  const next = bound(start.width + (event.clientX - start.x) * (side === "right" ? 2 : -2));
                  start.current = next;
                  setPreview(next);
                }}
                onPointerUp={(event) => {
                  const end = drag.current;
                  if (end?.pointer !== event.pointerId) return;
                  if (end.current !== end.width) setWidth(end.current);
                  cancel();
                }}
                onPointerCancel={cancel}
                onLostPointerCapture={cancel}
                onDoubleClick={() => setWidth(CHAT_CONTENT_WIDTH.default)}
                onKeyDown={(event) => {
                  if (event.key === "Escape") { cancel(); return; }
                  const delta = { ArrowLeft: -16, ArrowRight: 16 }[event.key];
                  if (delta !== undefined) {
                    event.preventDefault();
                    save(bound(visibleWidth + delta * (side === "right" ? 1 : -1)));
                  } else if (event.key === "Home" || event.key === "End") {
                    event.preventDefault();
                    save(event.key === "Home" ? CHAT_CONTENT_WIDTH.min : maximum);
                  }
                }}
              >
                <span
                  aria-hidden="true"
                  data-chat-width-grip=""
                  className={cn(
                    // A borderless tab rising from the slab into the gap above it.
                    "pointer-events-none absolute top-1 left-1/2 flex h-3 w-5 -translate-x-1/2 items-center justify-center rounded-t-[5px] bg-background transition-colors motion-reduce:transition-none",
                    preview !== null
                      ? "text-foreground"
                      : "text-text-tertiary group-hover:text-foreground group-focus-within:text-foreground",
                  )}
                >
                  <svg viewBox="0 0 12 8" className="h-2 w-3 fill-current">
                    <path d="M0 4 4 1v6Zm12 0L8 1v6ZM5.5 0h1v8h-1Z" />
                  </svg>
                </span>
              </div>
              <span
                aria-hidden="true"
                data-chat-width-guide=""
                className={cn(
                  "pointer-events-none absolute top-3 bottom-0 left-1/2 w-px -translate-x-1/2 bg-input-focus transition-opacity duration-150 motion-reduce:transition-none",
                  preview !== null ? "opacity-100" : "opacity-0 group-hover:opacity-100 group-focus-within:opacity-100",
                )}
              />
            </div>
          ))}
        </div>
      </div>
    </div>
  );

  return (
    <ChatHeaderCompactContext value={headerCompact}>
      <ChatHeaderAnimateContext value={headerAnimate}>
        <div
          ref={root}
          data-chat-content-layout=""
          className="relative h-full min-h-0"
          style={{ "--chat-content-width": `${width}px`, "--assistant-scrollbar-width": `${scrollbar}px`, "--assistant-content-inset": "calc(var(--assistant-scrollbar-width) + var(--chat-index-width, 0px))", "--assistant-composer-inset": composerInset === null ? undefined : `${composerInset}px` } as CSSProperties}
        >
          {children}
          {resizable && (gripSlot ? createPortal(grips, gripSlot) : grips)}
        </div>
      </ChatHeaderAnimateContext>
    </ChatHeaderCompactContext>
  );
}
