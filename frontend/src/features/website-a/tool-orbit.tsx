import { useEffect, useRef, type CSSProperties } from "react";
import { useWebsite } from "./website-context";
import { catalogEntries } from "./nyx-home/catalog-data";

/* The Tools hero: NyxID at the centre, the chat apps you ask from on an inner ring and the tools it works in on an
   outer ring. A chat app that is not open yet carries a "Coming soon" label. The logos rise in once; afterwards only the dashed rings turn, slowly. They pause on hover, off screen
   and in background tabs. Reduced motion shows the rings still. */

const SIZE = 480;
const C = SIZE / 2;
const INNER = 112;
const OUTER = 206;
const CHANNELS = [["telegram", "Telegram"], ["slack", "Slack"], ["discord", "Discord"], ["whatsapp", "WhatsApp"], ["x", "X"]] as const;
// Not open to users yet: shown with a visible "Coming soon" label.
const COMING_SOON = new Set<string>(["whatsapp"]);
const TOOLS = [
  ["gmail", "Gmail"], ["google-sheets", "Google Sheets"], ["stripe", "Stripe"], ["github", "GitHub"],
  ["hubspot", "HubSpot"], ["twilio", "Twilio"], ["google-calendar", "Google Calendar"], ["figma", "Figma"],
  ["notion", "Notion"], ["openai", "OpenAI"], ["airtable", "Airtable"], ["linear", "Linear"],
] as const;

// The site ships its own marks for these; the rest use the catalog's icon.
const LOCAL_ICONS = new Set(["telegram", "slack", "discord", "whatsapp", "x", "gmail", "google-sheets", "stripe", "github", "twilio", "google-calendar", "notion", "openai"]);
function logo(id: string) {
  return LOCAL_ICONS.has(id) ? `/landing/nyx/icons/${id}.svg` : catalogEntries.find((entry) => entry.id === id)?.icon ?? "";
}

type Point = { x: number; y: number };
function onRing(index: number, count: number, radius: number, offset: number): Point {
  const angle = ((offset + (360 / count) * index) * Math.PI) / 180;
  return { x: C + radius * Math.cos(angle), y: C + radius * Math.sin(angle) };
}
const channelAt = CHANNELS.map((_, index) => onRing(index, CHANNELS.length, INNER, -90));
const toolAt = TOOLS.map((_, index) => onRing(index, TOOLS.length, OUTER, -75));
const pct = (value: number) => `${(value / SIZE) * 100}%`;
const place = (p: Point, order: number) => ({ left: pct(p.x), top: pct(p.y), "--i": order }) as CSSProperties;

export function ToolOrbit() {
  const { language } = useWebsite();
  const zh = language === "zh";
  const orbit = useRef<HTMLDivElement>(null);

  // Off screen the rings stop turning and resume where they were.
  useEffect(() => {
    const element = orbit.current;
    if (!element || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(([entry]) => {
      element.toggleAttribute("data-offscreen", !entry?.isIntersecting);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  return (
    <div ref={orbit} className="stc-orbit" role="group" aria-label={zh ? "NyxID 位于中心，内圈是发起请求的聊天应用，外圈是执行任务的工具" : "NyxID at the centre, the chat apps you ask from on the inner ring and the tools it works in on the outer ring"}>
      <svg className="stc-orbit-lines" viewBox={`0 0 ${SIZE} ${SIZE}`} aria-hidden="true">
        <circle className="stc-orbit-ring stc-orbit-ring-in" cx={C} cy={C} r={INNER} />
        <circle className="stc-orbit-ring stc-orbit-ring-out" cx={C} cy={C} r={OUTER} />
      </svg>
      <span className="stc-orbit-core" style={place({ x: C, y: C }, 0)}>
        <img src="/nyxid-coloured-icon.svg" width="36" height="36" alt="NyxID" />
      </span>
      {CHANNELS.map(([id, name], index) => (
        <span key={id} className="stc-orbit-node is-channel" style={place(channelAt[index]!, index)} title={name}>
          <img src={logo(id)} width="20" height="20" alt={name} />
          {COMING_SOON.has(id) && <small>{zh ? "即将上线" : "Coming soon"}</small>}
        </span>
      ))}
      {TOOLS.map(([id, name], index) => (
        <span key={id} className="stc-orbit-node" style={place(toolAt[index]!, index + CHANNELS.length)} title={name}>
          <img src={logo(id)} width="22" height="22" alt={name} />
        </span>
      ))}
    </div>
  );
}

/** Says which ring is which; sits under the hero text. */
export function ToolOrbitKey() {
  const { language } = useWebsite();
  const zh = language === "zh";
  return (
    <p className="stc-orbit-key">
      <span><i className="is-in" aria-hidden="true" />{zh ? "内圈：从这里发起" : "Inner ring: where you ask"}</span>
      <span><i aria-hidden="true" />{zh ? "外圈：在这些工具里执行" : "Outer ring: where it works"}</span>
    </p>
  );
}
