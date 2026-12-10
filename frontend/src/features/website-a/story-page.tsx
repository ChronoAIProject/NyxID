import { useEffect, useId, useRef, type CSSProperties, type ReactNode } from "react";
import { ArrowRight, Check, ChevronDown, KeyRound, LockKeyhole } from "lucide-react";
import { SiteLink } from "./site-link";
import { useWebsite } from "./website-context";
import "./story-page.css";

export function StoryPage({ children, className = "" }: { children: ReactNode; className?: string }) {
  return <div className={`st-page ${className}`}>{children}</div>;
}

export type TrailStation = { label: ReactNode; object: ReactNode };
/** The pulse's stops are timed for exactly four stations. */
export type TrailStations = [TrailStation, TrailStation, TrailStation, TrailStation];

/** Who connects, through what, to which services: the schematic in the Your agent hero. */
export type StoryWiring = { label: string; clients: { name: ReactNode; icon?: string }[]; hub: { name: ReactNode; ways: ReactNode; key: ReactNode; vault: ReactNode }; services: { name: ReactNode; icon: string }[] };

/** A chat window that shows an assistant doing a job: the request, each app it used, then the reply. */
export type StoryChat = { label: string; app: string; icon: string; name: ReactNode; status: ReactNode; request: ReactNode; steps: { icon: string; text: ReactNode }[]; reply: ReactNode };

/** A sealed credential on an ink panel, and the path that shows where the key exists. */
export type StoryVault = { label: string; service: ReactNode; kind: ReactNode; secret: string; held: ReactNode; route: { who: ReactNode; what: ReactNode; key: ReactNode; nyx?: boolean; none?: boolean }[] };

export function StoryHero({ eyebrow, title, description, children, visual, trail, trailLabel, wiring, vault, chat }: { eyebrow?: ReactNode; title: ReactNode; description: ReactNode; children?: ReactNode; visual?: ReactNode; trail?: TrailStations; trailLabel?: string; wiring?: StoryWiring; vault?: StoryVault; chat?: StoryChat }) {
  if (trail) return <StoryTrailHero eyebrow={eyebrow} title={title} description={description} stations={trail} label={trailLabel}>{children}</StoryTrailHero>;
  if (chat) return <StoryChatHero eyebrow={eyebrow} title={title} description={description} chat={chat}>{children}</StoryChatHero>;
  if (vault) return <StoryVaultHero eyebrow={eyebrow} title={title} description={description} vault={vault}>{children}</StoryVaultHero>;
  if (wiring) return <StoryWiringHero eyebrow={eyebrow} title={title} description={description} wiring={wiring}>{children}</StoryWiringHero>;
  return <section className={`st-hero${visual ? " st-hero-split" : ""}`}>
    <div className="st-wrap st-hero-grid">
      <div className="st-hero-copy">
        {eyebrow && <p className="st-eyebrow">{eyebrow}</p>}
        <h1>{title}</h1>
        <p className="st-lead">{description}</p>
        {children && <div className="st-hero-actions">{children}</div>}
      </div>
      {visual && <div className="st-hero-visual">{visual}</div>}
    </div>
  </section>;
}

const order = (i: number) => ({ "--i": i }) as CSSProperties;

/** A hero that previews the page: one fictional job travels across a row of paper objects on the violet glow. */
function StoryTrailHero({ eyebrow, title, description, children, stations, label }: { eyebrow?: ReactNode; title: ReactNode; description: ReactNode; children?: ReactNode; stations: TrailStations; label?: string }) {
  const trackRef = useRef<HTMLDivElement>(null);
  // The stations light in order once the row is on screen; until then the sequence holds its first frame.
  // Server HTML has no attribute, so the row also plays when scripts never load.
  useEffect(() => {
    const track = trackRef.current;
    if (!track || typeof IntersectionObserver === "undefined") return;
    track.dataset.trail = "wait";
    const observer = new IntersectionObserver((entries) => {
      if (!entries.some((entry) => entry.isIntersecting)) return;
      track.dataset.trail = "play";
      observer.disconnect();
    }, { threshold: 0.5 });
    observer.observe(track);
    return () => observer.disconnect();
  }, []);
  return <section className="st-hero st-ground st-trail">
    <div className="st-ground-glow" aria-hidden="true" />
    <div className="st-wrap">
      <div className="st-trail-head">
        <div>
          {eyebrow && <p className="st-ground-label st-rise" style={order(0)}>{eyebrow}</p>}
          <h1 className="st-rise" style={order(1)}>{title}</h1>
        </div>
        <div>
          <p className="st-lead st-rise" style={order(2)}>{description}</p>
          {children && <div className="st-hero-actions st-rise" style={order(3)}>{children}</div>}
        </div>
      </div>
      <div ref={trackRef} className="st-trail-track">
        <div className="st-trail-rail" aria-hidden="true"><span className="st-trail-runner"><span className="st-trail-pulse" /></span></div>
        <ol className="st-trail-stations" aria-label={label}>
          {stations.map((station, index) => <li key={index} className="st-trail-station" style={order(index)}>
            <span className="st-trail-step"><span>{String(index + 1).padStart(2, "0")}</span>{station.label}</span>
            <div className="st-trail-object">{station.object}</div>
          </li>)}
        </ol>
      </div>
    </div>
  </section>;
}

/** A schematic on paper: clients on the left, NyxID in the middle, services on the right; the wires draw in. */
function StoryWiringHero({ eyebrow, title, description, children, wiring }: { eyebrow?: ReactNode; title: ReactNode; description: ReactNode; children?: ReactNode; wiring: StoryWiring }) {
  return <section className="st-hero st-wiring">
    <div className="st-wrap">
      <div className="st-wiring-head">
        <div>
          {eyebrow && <p className="st-ground-label st-rise" style={order(0)}>{eyebrow}</p>}
          <h1 className="st-rise" style={order(1)}>{title}</h1>
        </div>
        <div>
          <p className="st-lead st-rise" style={order(2)}>{description}</p>
          {children && <div className="st-hero-actions st-rise" style={order(3)}>{children}</div>}
        </div>
      </div>
      <div className="st-wiring-map" role="img" aria-label={wiring.label}>
        <ul className="st-wiring-col is-left">
          {wiring.clients.map((client, index) => <li key={index} style={order(index)}>{client.icon ? <img src={`/landing/nyx/icons/${client.icon}.svg`} width="18" height="18" alt="" /> : <span className="st-wiring-code">{"{}"}</span>}{client.name}<i className="st-wiring-wire" /></li>)}
        </ul>
        <div className="st-wiring-hub">
          <p className="st-wiring-name">{wiring.hub.name}</p>
          <p className="st-wiring-ways">{wiring.hub.ways}</p>
          <p className="st-wiring-key"><KeyRound size={14} aria-hidden="true" />{wiring.hub.key}</p>
          <p className="st-wiring-vault">{wiring.hub.vault}</p>
        </div>
        <ul className="st-wiring-col is-right">
          {wiring.services.map((service, index) => <li key={index} style={order(index + wiring.clients.length)}><i className="st-wiring-wire" /><span className="st-wiring-label"><img src={`/landing/nyx/icons/${service.icon}.svg`} width="18" height="18" alt="" />{service.name}</span></li>)}
        </ul>
      </div>
    </div>
  </section>;
}

/**
 * The vault: an ink panel on the paper page. CSS alone seals the token (a row of dots wipes across it one character at a
 * time), so the HTML is complete and already shows the sealed state's words before any script loads.
 */
function StoryVaultHero({ eyebrow, title, description, children, vault }: { eyebrow?: ReactNode; title: ReactNode; description: ReactNode; children?: ReactNode; vault: StoryVault }) {
  return <section className="st-hero st-vault">
    <div className="st-vault-panel">
      <div className="st-vault-lines" aria-hidden="true" />
      <div className="st-wrap st-vault-layout">
        <div>
          {eyebrow && <p className="st-ground-label st-rise" style={order(0)}>{eyebrow}</p>}
          <h1 className="st-rise" style={order(1)}>{title}</h1>
          <p className="st-lead st-rise" style={order(2)}>{description}</p>
          {children && <div className="st-hero-actions st-rise" style={order(3)}>{children}</div>}
        </div>
        <div className="st-vault-safe st-rise" style={order(3)} role="img" aria-label={vault.label}>
          <div className="st-vault-head"><span>{vault.service}</span><span>{vault.kind}</span></div>
          <div className="st-vault-secret">
            <code style={{ "--chars": vault.secret.length } as CSSProperties}><span>{vault.secret}</span><span className="st-vault-mask">{"•".repeat(vault.secret.length)}</span></code>
            <span className="st-vault-lock"><LockKeyhole size={16} aria-hidden="true" /></span>
          </div>
          <p className="st-vault-held">{vault.held}</p>
          <ol className="st-vault-route">
            {vault.route.map((row, index) => <li key={index} className={row.nyx ? "is-nyx" : undefined}>
              <span className="st-vault-who">{row.who}</span>
              <span className="st-vault-what">{row.what}</span>
              <span className={`st-vault-key${row.none ? " is-none" : ""}`}>{row.key}</span>
            </li>)}
          </ol>
        </div>
      </div>
    </div>
  </section>;
}

const at = (ms: number) => ({ "--at": `${ms}ms` }) as CSSProperties;

/**
 * The chat window. Every message is in the HTML from the start; CSS alone reveals them in order, so the page is complete
 * before scripts load. The typing dots share the reply's place, so nothing moves when the reply arrives.
 */
function StoryChatHero({ eyebrow, title, description, children, chat }: { eyebrow?: ReactNode; title: ReactNode; description: ReactNode; children?: ReactNode; chat: StoryChat }) {
  const stepsStart = 1100, stepGap = 600, typingAt = stepsStart + chat.steps.length * stepGap;
  return <section className="st-hero st-chat">
    <div className="st-wrap st-chat-layout">
      <div>
        {eyebrow && <p className="st-ground-label st-rise" style={order(0)}>{eyebrow}</p>}
        <h1 className="st-rise" style={order(1)}>{title}</h1>
        <p className="st-lead st-rise" style={order(2)}>{description}</p>
        {children && <div className="st-hero-actions st-rise" style={order(3)}>{children}</div>}
      </div>
      <div className="st-chat-window st-rise" style={order(3)} role="img" aria-label={chat.label}>
        <div className="st-chat-bar">
          <img src={`/landing/nyx/icons/${chat.icon}.svg`} width="18" height="18" alt="" />
          <span><b>{chat.name}</b><small>{chat.status}</small></span>
        </div>
        <div className="st-chat-body">
          <p className="st-chat-msg is-you" style={at(400)}>{chat.request}</p>
          <ul className="st-chat-steps">
            {chat.steps.map((step, index) => <li key={index} style={at(stepsStart + index * stepGap)}><img src={`/landing/nyx/icons/${step.icon}.svg`} width="14" height="14" alt="" /><span>{step.text}</span><Check size={14} aria-hidden="true" /></li>)}
          </ul>
          <div className="st-chat-reply">
            <p className="st-chat-typing" style={at(typingAt)}><span /><span /><span /></p>
            <p className="st-chat-msg is-bot" style={at(typingAt + 800)}>{chat.reply}</p>
          </div>
        </div>
      </div>
    </div>
  </section>;
}

export function StorySection({ id, label, title, description, children, className = "" }: { id?: string; label?: ReactNode; title?: ReactNode; description?: ReactNode; children: ReactNode; className?: string }) {
  const generated = useId();
  const titleId = `${id ?? generated}-title`;
  return <section id={id} className={`st-section ${className}`} aria-labelledby={title ? titleId : undefined}>
    <div className="st-wrap">
      {(title || description || label) && <div className="st-section-head">
        {label && <p className="st-eyebrow">{label}</p>}
        {title && <h2 id={titleId}>{title}</h2>}
        {description && <p className="st-lead">{description}</p>}
      </div>}
      {children}
    </div>
  </section>;
}

export function StorySplit({ children, reverse = false, align = "center", className = "" }: { children: ReactNode; reverse?: boolean; align?: "center" | "start"; className?: string }) {
  return <div className={`st-split${reverse ? " st-split-reverse" : ""}${align === "start" ? " st-split-start" : ""} ${className}`}>{children}</div>;
}

export function StoryLink({ href, children, primary = false }: { href: string; children: ReactNode; primary?: boolean }) {
  return <SiteLink className={primary ? "st-button" : "st-link"} href={href}>{children}<ArrowRight size={17} aria-hidden="true" /></SiteLink>;
}

export function StoryNext({ title, description, href, label, secondaryHref, secondaryLabel }: { title: ReactNode; description?: ReactNode; href: string; label: ReactNode; secondaryHref?: string; secondaryLabel?: ReactNode }) {
  return <section className="st-next"><div className="st-wrap"><div className="st-next-inner">
    <div><h2>{title}</h2>{description && <p>{description}</p>}</div>
    <div className="st-actions"><StoryLink href={href}>{label}</StoryLink>{secondaryHref && secondaryLabel && <StoryLink href={secondaryHref}>{secondaryLabel}</StoryLink>}</div>
  </div></div></section>;
}

export function StoryDetails({ summary, children, open }: { summary: ReactNode; children: ReactNode; open?: boolean }) {
  return <details className="st-details" open={open}><summary className="list-none">{summary}<ChevronDown size={18} aria-hidden="true" /></summary><div className="st-details-body">{children}</div></details>;
}

export function AppPill({ name, icon, soon = false }: { name: string; icon?: string; soon?: boolean }) {
  const { language } = useWebsite();
  return <span className="st-app">{icon && <img src={`/landing/nyx/icons/${icon}.svg`} width="20" height="20" alt="" />}<span>{name}</span>{soon && <small>{language === "zh" ? "即将推出" : "Coming soon"}</small>}</span>;
}
