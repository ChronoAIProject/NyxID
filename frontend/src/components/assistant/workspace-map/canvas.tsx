import { useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Maximize, Minus, Plus } from "lucide-react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { AssistantButton as Button } from "../ui/button";
import { arrange, type Box, type Vertex } from "./layout";

export const card = "relative rounded-[14px] border border-line bg-box shadow-box";
export const focus = "focus-visible:outline-2 focus-visible:outline-violet-deep focus-visible:outline-offset-2";

// Native scroll, links and buttons keep tab order and keyboard activation
// independent of scale. The same traversal drives the unscaled outline.
export function Canvas({ nodes, outline, toolbar, render, actions, incomplete }: {
  nodes: Vertex[];
  outline: boolean;
  toolbar?: ReactNode;
  actions?: ReactNode;
  render: (box: Box) => ReactNode;
  incomplete?: boolean;
}) {
  const graph = arrange(nodes, false);
  const id = useId();
  return <MapViewport outline={outline} toolbar={toolbar} actions={actions} size={graph} incomplete={incomplete || graph.incomplete}>
    {outline ? <div role="list" className="space-y-2 py-3 md:px-4">
      {graph.boxes.map(box => {
        const indent = Math.min(4, Math.max(0, box.depth));
        return <div key={box.id} role="listitem" className={indent ? "relative border-l border-line-strong pl-4 before:absolute before:top-6 before:left-0 before:w-4 before:border-t before:border-line-strong" : ""}
          style={{ marginInlineStart: indent ? indent * 14 - 6 : 0 }}>{render(box)}</div>;
      })}
    </div> : <>
      <svg className="pointer-events-none absolute inset-0 size-full" aria-hidden>
        <defs>{["solid", "wait"].map(kind =>
          <marker key={kind} id={id + kind} markerWidth="7" markerHeight="7" refX="5" refY="3" orient="auto">
            <path d="M0 0L6 3L0 6Z" fill={kind === "wait" ? "var(--color-ask)" : "var(--color-text-tertiary)"} />
          </marker>)}</defs>
        {graph.edges.map(edge => <path key={edge.id} d={edge.path} fill="none" strokeWidth="1.4"
          stroke={edge.wait ? "var(--color-ask)" : "var(--color-text-tertiary)"} strokeOpacity={edge.wait ? 1 : .68}
          strokeDasharray={edge.wait ? "5 4" : undefined} markerEnd={`url(#${id}${edge.wait ? "wait" : "solid"})`} />)}
      </svg>
      {graph.boxes.map(box => <div key={box.id} className="absolute cursor-auto"
        style={{ left: box.x, top: box.y, width: box.width, height: box.height }}>{render(box)}</div>)}
    </>}
  </MapViewport>;
}

// Work has fixed coordinates. Team uses content-sized rows, including
// wrapping waits and owner lines, so measure the unscaled grid for Fit.
export function MapViewport({ size, outline, embedded, toolbar, children, actions, incomplete, columns = 1 }: {
  size?: { width: number; height: number };
  columns?: number;
  outline: boolean;
  embedded?: boolean;
  toolbar?: ReactNode;
  actions?: ReactNode;
  children: ReactNode | ((columns: number) => ReactNode);
  incomplete?: boolean;
}) {
  const content = useRef<HTMLDivElement>(null);
  const [height, setHeight] = useState(0);
  const viewport = useRef<HTMLDivElement>(null);
  const drag = useRef<{ x: number; y: number } | null>(null);
  const [width, setWidth] = useState(0);
  const [zoom, setZoom] = useState<number | "fit">();
  const fluid = !size;
  useLayoutEffect(() => {
    const el = viewport.current;
    if (!el || !window.ResizeObserver) return;
    const observer = new ResizeObserver(() => {
      if (fluid && content.current) setHeight(content.current.offsetHeight);
      // Docking chat narrows the viewport. Keep its existing zoom and pan.
      if (el.closest("[data-workspace-chat-open]")) setWidth(previous => previous || el.clientWidth);
      else setWidth(el.clientWidth);
    });
    observer.observe(el);
    if (fluid && content.current) observer.observe(content.current);
    return () => observer.disconnect();
  }, [outline, fluid]);
  // Keep one column per department when it fits at 80% or better.
  // Narrower screens wrap the columns without shrinking the type further.
  // Each column needs 272px, plus a 12px gap and 16px outer padding.
  const capacity = width ? Math.floor((width / .8 - 20) / 284) : 4;
  const across = Math.max(1, Math.min(columns, columns === 4 && capacity === 3 ? 2 : capacity));
  const graph = size ?? { width: Math.max(width, across * 284 + 20), height };
  const body = typeof children === "function" ? children(outline ? 1 : across) : children;
  const fit = Math.min(1, (width || graph.width) / graph.width, 760 / Math.max(graph.height, 1));
  const scale = zoom === "fit" ? fit : zoom ?? Math.max(.8, fit);
  // Keep the goal in view when a new page widens a layer. Zoom about the
  // viewport center and preserve manual pan through status-only updates.
  const previous = useRef<{ width: number; scale: number } | null>(null);
  useLayoutEffect(() => {
    const el = viewport.current;
    const old = previous.current;
    if (!el) { previous.current = null; return; }
    const center = el.clientWidth / 2;
    const offset = old && old.width * old.scale > el.clientWidth
      ? (el.scrollLeft + center) / old.scale - old.width / 2 : 0;
    el.scrollLeft = (graph.width / 2 + offset) * scale - center;
    previous.current = { width: graph.width, scale };
  }, [graph.width, outline, scale, width]);
  return <>
    {(!embedded || (!outline && !!width && graph.width > width / .8)) && <div className="flex flex-wrap items-center gap-2 border-b border-line pb-3 md:bg-slab md:px-4 md:py-3">
      {toolbar}
      <div className="ml-auto flex flex-wrap items-center gap-1">
        {actions}
        {!outline && <>
          <div className="mx-2 h-4 w-px bg-line-strong" />
          <Button variant="text" size="icon" disabled={scale <= .2} aria-label={t("Zoom out")} onClick={() => setZoom(Math.max(.2, scale - .1))}><Minus /></Button>
          <output className="min-w-11 text-center type-secondary tabular-nums">{Math.round(scale * 100)}%</output>
          <Button variant="text" size="icon" disabled={scale >= 2} aria-label={t("Zoom in")} onClick={() => setZoom(Math.min(2, scale + .1))}><Plus /></Button>
          <Button variant="text" title={t("Fit to screen")} onClick={() => {
            if (viewport.current) setWidth(viewport.current.clientWidth);
            setZoom("fit");
          }}><Maximize />{t("Fit")}</Button>
        </>}
      </div>
    </div>}
    {(incomplete) && <p role="status" className="p-3 text-center type-secondary text-ask">{t("This map is incomplete. Some details are missing.")}</p>}
    {outline ? body : <div ref={viewport} tabIndex={0} aria-label={t("Map")} role="region"
      className="max-h-[760px] cursor-grab overflow-auto focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep active:cursor-grabbing"
      onPointerDown={e => {
        if (e.pointerType !== "mouse" || e.button !== 0 || (e.target as Element).closest("a,button,summary,span[tabindex]")) return;
        const el = e.currentTarget;
        drag.current = { x: e.clientX + el.scrollLeft, y: e.clientY + el.scrollTop };
        el.setPointerCapture(e.pointerId);
        e.preventDefault();
      }}
      onLostPointerCapture={() => { drag.current = null; }}
      onPointerMove={e => {
        if (!drag.current) return;
        e.currentTarget.scrollTo(drag.current.x - e.clientX, drag.current.y - e.clientY);
      }}>
      <div className="relative mx-auto overflow-clip" style={{ width: graph.width * scale, height: graph.height * scale }}>
        <div ref={content} className="absolute origin-top-left" style={{ width: graph.width, height: size?.height, transform: `scale(${scale})` }}>
          {body}
        </div>
      </div>
    </div>}
  </>;
}
