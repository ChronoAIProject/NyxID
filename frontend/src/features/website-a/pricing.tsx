import { useId, useState, type CSSProperties } from "react";
import { Boxes, Building2, CreditCard, KeyRound, LifeBuoy, MessagesSquare, ReceiptText, ShieldCheck, type LucideIcon } from "lucide-react";
import copy from "./pricing-copy.json";
import { catalogEntries } from "./nyx-home/catalog-data";
import { StoryDetails, StoryLink, StoryNext, StoryPage, StorySection } from "./story-page";
import { useWebsite } from "./website-context";
import "./commercial-story.css";

const order = (i: number) => ({ "--i": i }) as CSSProperties;

// Slider stops in US dollars. Uneven on purpose: small accounts get fine steps, large ones reach far.
const USAGE_STOPS = [10, 25, 50, 100, 250, 500, 1000, 2500, 5000];
const DEFAULT_STOP = 3; // US$100, the worked example before anyone touches the slider
const LAST_STOP = USAGE_STOPS.length - 1;
const usageAt = (stop: number) => USAGE_STOPS[Math.min(Math.max(stop, 0), LAST_STOP)] ?? 100;
const MARKUP = 0.15;
const SINGAPORE_GST = 0.09;

// Whole cents, so every line is rounded once and the lines always add up to the total.
const money = (cents: number) =>
  `US$${(cents / 100).toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
const dollars = (amount: number) => `US$${amount.toLocaleString("en-US")}`;

function priceLines(usageDollars: number) {
  const usage = usageDollars * 100;
  const markup = Math.round(usage * MARKUP);
  const beforeTax = usage + markup;
  const gst = Math.round(beforeTax * SINGAPORE_GST);
  return [usage, markup, beforeTax, gst, beforeTax + gst];
}

type PricingCopy = (typeof copy)["en"];

/** The worked example as a receipt the reader can change: usage on a slider, Singapore GST on a switch. */
function MarkupCalculator({ c }: { c: PricingCopy }) {
  const [stop, setStop] = useState(DEFAULT_STOP);
  const [withGst, setWithGst] = useState(true);
  const id = useId();
  const usage = usageAt(stop);
  const amounts = priceLines(usage);
  // Without GST the receipt ends at "Usage price before GST".
  const rows = c.exampleRows.slice(0, withGst ? 5 : 3);
  const fill = `${(stop / LAST_STOP) * 100}%`;

  return (
    <>
      <div className="stc-basis-copy">
        <p className="st-lead">{c.commitmentDescription}</p>
        <p className="stc-basis-why">{c.markupText}</p>
        <div className="stc-calc" role="group" aria-labelledby={`${id}-heading`}>
          <p className="st-ground-label" id={`${id}-heading`}>
            {c.calcHeading}
          </p>
          <div className="stc-calc-row">
            <label htmlFor={`${id}-usage`}>{c.calcLabel}</label>
            <output htmlFor={`${id}-usage`}>{dollars(usage)}</output>
          </div>
          <input
            id={`${id}-usage`}
            className="stc-calc-range"
            type="range"
            min={0}
            max={LAST_STOP}
            step={1}
            value={stop}
            aria-valuetext={dollars(usage)}
            style={{ "--fill": fill } as CSSProperties}
            onChange={(event) => setStop(Number(event.target.value))}
          />
          <div className="stc-calc-scale" aria-hidden="true">
            <span>{dollars(usageAt(0))}</span>
            <span>{dollars(usageAt(LAST_STOP))}</span>
          </div>
          <label className="stc-calc-switch">
            <input type="checkbox" role="switch" checked={withGst} onChange={(event) => setWithGst(event.target.checked)} />
            <span className="stc-switch-track" aria-hidden="true" />
            {c.calcGst}
          </label>
        </div>
      </div>
      <figure className="stc-receipt stc-receipt-basis">
        <div className="stc-ticket-wrap">
          <div className="stc-ticket">
            <p className="stc-ticket-head" id={`${id}-receipt`}>
              {c.exampleLabel}
            </p>
            <dl className="stc-lines" aria-labelledby={`${id}-receipt`}>
              {rows.map((row, index) => (
                <div key={row.label} className={[row.total ? "is-total" : "", index >= 3 ? "is-gst" : ""].join(" ").trim() || undefined}>
                  <dt>{row.label}</dt>
                  <dd>{money(amounts[index] ?? 0)}</dd>
                </div>
              ))}
            </dl>
          </div>
        </div>
        <figcaption>{c.exampleNote}</figcaption>
      </figure>
    </>
  );
}

// The tool count rounded down to a lower ten, so "More than 90 tools" stays true as the directory grows
// and between catalog snapshots (98 shows as 90).
const TOOLS_FLOOR = Math.floor((catalogEntries.length - 1) / 10) * 10;

// The logos on the tools card: well-known apps from the directory. The site ships its own marks for some; the rest use the catalog's icon.
const TOOL_LOGOS = ["google-calendar", "gmail", "notion", "github", "slack", "stripe", "google-sheets", "linear", "hubspot"];
const LOCAL_LOGOS = new Set(["google-calendar", "gmail", "notion", "github", "slack", "stripe", "google-sheets"]);
const toolLogo = (id: string) => (LOCAL_LOGOS.has(id) ? `/landing/nyx/icons/${id}.svg` : catalogEntries.find((entry) => entry.id === id)?.icon ?? "");

// One icon per point in "What's included", keyed by the copy's `icon` field.
const OFFER_ICONS: Record<string, LucideIcon> = {
  models: Boxes,
  accounts: Building2,
  bill: ReceiptText,
  payments: CreditCard,
  keys: KeyRound,
  approvals: ShieldCheck,
  channels: MessagesSquare,
  support: LifeBuoy,
};

// Effective pricing policy: chrono-finance#315, decisions D2, D3 and D5.
// Every figure and policy sentence comes from pricing-copy.json; the tool count comes from the catalog, rounded down.
// The page leads with what you get; the 15% is stated once, lower down, beside a worked example.
// Each fact is said once: the hero answers the questions (the tool count featured), "What's included" lists the offer,
// the markup section states the exact rule and what it pays for, and the FAQ holds only what the page has not said.
export function PricingSection() {
  const s = useWebsite();
  const c = copy[s.language];
  const zh = s.language === "zh";
  // the answer that carries the tool count is the featured one; the rest keep their order
  const featured = c.answers.find((item) => item.answer.includes("{count}")) ?? c.answers[0]!;
  const others = c.answers.filter((item) => item !== featured);
  // "Your own account stays on that account" has one exception (X), so those lines carry a mark that the note under the answers explains.
  const noteMark = <span className="stc-note-mark" aria-hidden="true">*</span>;

  return (
    <StoryPage className="st-commercial stc-pricing">
      <section className="st-hero stc-qhero" aria-labelledby="pricing-title">
        <div className="st-wrap">
          <div className="stc-qhead">
            <p className="st-ground-label st-rise" style={order(0)}>{c.label}</p>
            <h1 id="pricing-title" className="st-rise" style={order(1)}>
              {c.heading}
              <br />
              <em>{c.highlight}</em>
            </h1>
            <div className="stc-qside">
              <p className="st-lead st-rise" style={order(2)}>{c.description}{noteMark}</p>
              <div className="st-hero-actions st-rise" style={order(3)}>
                <StoryLink href={s.authHref("register")} primary>
                  {c.start}
                </StoryLink>
              </div>
            </div>
          </div>
          {/* The tools answer is the long one, so it gets a wide card with the logos it talks about; the other three stack beside it. */}
          <div className="stc-answers">
            <section className="stc-tools-card st-rise" style={order(4)} aria-labelledby="pricing-tools-question">
              <p className="stc-question" id="pricing-tools-question">{featured.question}</p>
              <p className="stc-tools-answer">{featured.answer.replace("{count}", String(TOOLS_FLOOR))}</p>
              <ul className="stc-tools-logos" aria-hidden="true">
                {TOOL_LOGOS.map((id, index) => (
                  <li key={id} style={order(index)}><img src={toolLogo(id)} alt="" width="20" height="20" loading="lazy" /></li>
                ))}
              </ul>
              <p className="stc-tools-text">{featured.text}{featured.note && noteMark}</p>
            </section>
            <dl className="stc-answer-stack">
              {others.map((item, index) => (
                <div key={item.question} className="st-rise" style={order(5 + index)}>
                  <dt className="stc-question">{item.question}</dt>
                  <dd className="stc-answer">{item.answer}</dd>
                  <dd className="stc-answer-text">{item.text}{item.note && noteMark}</dd>
                </div>
              ))}
            </dl>
          </div>
          <p className="stc-footnote st-rise" style={order(8)}>{noteMark} {c.footnote}</p>
        </div>
      </section>

      {/* What you get for the price, before the rule that prices it. */}
      <StorySection id="whats-included" className="stc-offer" label={c.offerLabel} title={c.offerHeading}>
        <ul className="stc-offer-grid">
          {c.offerItems.map((item) => {
            const Icon = OFFER_ICONS[item.icon] ?? Boxes;
            return (
              <li key={item.title}>
                <span className="stc-offer-icon" aria-hidden="true"><Icon size={18} /></span>
                <h3>{item.title}</h3>
                <p>{item.text}</p>
              </li>
            );
          })}
        </ul>
      </StorySection>

      {/* Lower down: the exact rule, what the 15% pays for, and a calculator beside the receipt it fills in. */}
      <StorySection
        id="price-basis"
        label={c.basisLabel}
        title={
          <>
            {c.commitmentHeading}
            {zh ? "" : " "}
            <em>{c.commitmentHighlight}</em>
          </>
        }
      >
        <div className="stc-basis-split">
          <MarkupCalculator c={c} />
        </div>
      </StorySection>

      <StorySection id="pricing-questions" className="stc-faq" title={c.faqHeading}>
        <div className="stc-faq-list">
          {c.faqs.map((faq) => (
            <StoryDetails key={faq.question} summary={faq.question}>
              <p>{faq.answer}</p>
            </StoryDetails>
          ))}
        </div>
      </StorySection>

      {/* The pricing path ends with the people who can answer what the policy does not. */}
      <StoryNext
        title={zh ? "关于套餐或自托管还有问题？" : "Questions about bundles or self-hosting?"}
        href={s.siteHref("/contact")}
        label={c.talk}
      />
    </StoryPage>
  );
}
