import { readFileSync, readdirSync } from "node:fs";
import { resolve } from "node:path";
import { fireEvent, render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { CUSTOM_SERVICE_SLUGS, SERVICE_ICONS, SPEC_CATALOG_SLUGS } from "@/components/service-icons";
import { DEFAULT_COLORS, contrastRatio } from "@/lib/theme-colors";
import { BrandIcon } from "./brand-icon";
import { BRANDS, brandFor, type BrandMark } from "./brand-marks";

const FOLDER = resolve(import.meta.dirname, "../../../public/assistant/brands");
const files = readdirSync(FOLDER).filter((name) => name.endsWith(".svg")).map((name) => name.slice(0, -4)).sort();
const named = [...new Set(Object.values(BRANDS).map((brand) => brand.file))].sort();
/** Third-party services with a mark that the catalogue does not seed. */
const EXTRA = ["api-n8n", "api-zoho-mail"];
/** Our own services have no colour mark. */
const ONE_COLOUR = CUSTOM_SERVICE_SLUGS.filter((slug) => !EXTRA.includes(slug));

describe("brand marks", () => {
  it.each([...SPEC_CATALOG_SLUGS, ...EXTRA])("shows %s in colour, with a one-colour glyph to match", (slug) => {
    const { container } = render(<BrandIcon slug={slug} />);
    expect(container.querySelector("img[data-brand-icon]")).toHaveAttribute("src", `/assistant/brands/${brandFor(slug)?.file}.svg`);
    expect(container.querySelector("[data-slug], [data-fallback]")).toBeNull();
    expect(SERVICE_ICONS[slug]).toBeDefined();
  });

  it("covers every registered slug and alias except the one-colour services", () => {
    const bare = ONE_COLOUR.map((slug) => slug.replace(/^(?:api|llm)-/, ""));
    expect(Object.keys(SERVICE_ICONS).filter((slug) => !brandFor(slug)).sort())
      .toEqual([...new Set([...ONE_COLOUR, ...bare])].sort());
  });

  it.each([
    ["openai", "openai"],
    ["anthropic", "anthropic"],
    ["tools-firecrawl", "firecrawl"],
    ["tools-elevenlabs", "elevenlabs"],
    ["platform-telnyx", "telnyx"],
    ["posthog-eu", "posthog"],
    ["supabase-management", "supabase"],
    ["api-ifttt-mcp", "ifttt"],
    ["api-lark-bot", "lark"],
    ["api-feishu", "lark"],
    ["api-feishu-bot", "lark"],
    ["zoho-mail", "zoho-mail"],
    ["api-google-workspace", "google"],
    // Approvals adds `api-` to the slug a request names.
    ["api-llm-openai-codex", "openai"],
    ["api-tools-firecrawl", "firecrawl"],
    ["api-api-github", "github"],
    ["api-aws-cost-explorer", "aws-cost-explorer"],
  ])("resolves %s to %s", (slug, file) => {
    expect(brandFor(slug)?.file).toBe(file);
  });

  it("draws one glyph per brand: the same for services that share a mark, its own for every other", () => {
    const shapes = new Map<string, Set<string>>();
    for (const slug of [...SPEC_CATALOG_SLUGS, ...EXTRA]) {
      const Glyph = SERVICE_ICONS[slug]!;
      const { container, unmount } = render(<Glyph />);
      const shape = [...container.querySelectorAll("path, polygon, rect, circle")]
        .map((part) => ["d", "points", "x", "y", "width", "height", "cx", "cy", "r"].map((name) => part.getAttribute(name)).join()).join("|");
      const { file } = brandFor(slug)!;
      shapes.set(file, (shapes.get(file) ?? new Set()).add(shape));
      unmount();
    }
    expect([...shapes].filter(([, drawn]) => drawn.size > 1).map(([file]) => file), "several glyphs for one mark").toEqual([]);
    expect(new Set([...shapes.values()].flatMap((drawn) => [...drawn])).size, "one glyph for several marks").toBe(shapes.size);
  });

  it.each([
    "aws-cost-explorer", "llm-google-ai", "llm-openrouter", "api-reddit", "api-zoom",
  ])("draws the %s glyph from its colour mark", (slug) => {
    const Glyph = SERVICE_ICONS[slug]!;
    const { container } = render(<Glyph />);
    const outline = container.querySelector("path")!.getAttribute("d")!;
    expect(readFileSync(resolve(FOLDER, `${brandFor(slug)!.file}.svg`), "utf8")).toContain(outline);
  });

  it("leaves other services to the shared icon", () => {
    expect(brandFor("api-acme")).toBeUndefined();
    expect(brandFor("constructor")).toBeUndefined();
    const { container } = render(<BrandIcon slug="api-acme" iconUrl="https://cdn.example.com/acme.svg" />);
    expect(container.querySelector("[data-brand-icon]")).toBeNull();
    expect(container.querySelector('img[src="https://cdn.example.com/acme.svg"]')).toBeInTheDocument();
  });

  it("falls back to the one-colour glyph when a mark does not load, then tries the next service", () => {
    const { container, rerender } = render(<BrandIcon slug="api-slack" size="xs" className="opacity-50" />);
    fireEvent.error(container.querySelector("img")!);
    expect(container.querySelector("img")).toBeNull();
    expect(container.querySelector('[data-slug="api-slack"]')).toHaveClass("!h-4", "opacity-50");
    rerender(<BrandIcon slug="api-discord" size="xs" />);
    expect(container.querySelector("img")).toHaveAttribute("data-brand-icon", "discord");
  });

  it("finds the one-colour glyph for a stacked prefix too", () => {
    const { container } = render(<BrandIcon slug="api-llm-openai" />);
    fireEvent.error(container.querySelector("img")!);
    expect(container.querySelector('[data-slug="llm-openai"]')).toBeInTheDocument();
  });

  it.each([
    "llm-cohere", "api-dialpad", "api-posthog", "api-posthog-eu", "api-sentry",
    "api-lark", "api-lark-bot", "api-feishu", "api-feishu-bot", "lark", "feishu-bot",
  ])("puts %s on a white plate at night", (slug) => {
    const { container } = render(<BrandIcon slug={slug} />);
    expect(container.querySelector("img")).toHaveClass("dark:bg-white", "dark:p-0.5");
  });

  it("changes only black, white and dark-detailed marks at night", () => {
    const { container, rerender } = render(<BrandIcon slug="api-github" />);
    const mark = () => container.querySelector("img");
    expect(mark()).toHaveClass("dark:invert");
    expect(mark()).not.toHaveClass("dark:bg-white");
    rerender(<BrandIcon slug="api-sentry" />);
    expect(mark()).toHaveClass("dark:bg-white", "h-5");
    expect(mark()).not.toHaveClass("dark:invert");
    rerender(<BrandIcon slug="api-slack" />);
    expect(mark()?.className).not.toContain("dark:");
  });
});

/** Every colour an SVG paints with, as `#rrggbb`; a shape with no fill of its own paints black. */
function paints(svg: string): string[] {
  const doc = new DOMParser().parseFromString(svg, "text/html");
  const rules = new Map([...svg.matchAll(/\.([\w-]+)[^{}]*\{([^}]*)\}/g)].map((rule) => [rule[1]!, rule[2]!]));
  const own = (element: Element, name: string): string | undefined => {
    const css = [element.getAttribute("style"), ...(element.getAttribute("class") ?? "").split(/\s+/).map((key) => rules.get(key))].join(";");
    return css.match(new RegExp(`(?:^|[;\\s])${name}\\s*:\\s*([^;]+)`))?.[1]?.trim() ?? element.getAttribute(name) ?? undefined;
  };
  const inherited = (element: Element | null, name: string): string | undefined =>
    element ? own(element, name) ?? inherited(element.parentElement, name) : undefined;
  // A mask or clip shapes the mark without painting it.
  const painted = [...doc.querySelectorAll("path, rect, circle, ellipse, polygon, stop")]
    .filter((element) => !element.closest("mask, clipPath"));
  const values = painted.flatMap((element) =>
    element.tagName.toLowerCase() === "stop"
      ? [own(element, "stop-color")]
      : [inherited(element, "fill") ?? "#000", inherited(element, "stroke")]);
  const named: Readonly<Record<string, string>> = { black: "#000000", white: "#ffffff", currentcolor: "#000000", gold: "#ffd700" };
  return [...new Set(values.flatMap((value) => {
    const color = value?.toLowerCase() ?? "none";
    if (color === "none" || color === "transparent" || color.startsWith("url(")) return [];
    const hex = named[color] ?? color.replace(/^#(.)(.)(.)$/, "#$1$1$2$2$3$3");
    if (!/^#[0-9a-f]{6}$/.test(hex)) throw new Error(`Write ${value} as a hex colour`);
    return [hex];
  }))];
}

const isNeutral = (hex: string) => {
  const channels = [1, 3, 5].map((at) => parseInt(hex.slice(at, at + 2), 16));
  return Math.max(...channels) - Math.min(...channels) <= 8;
};

describe("brand mark files", () => {
  it("has one file for every mark and no leftovers", () => {
    expect(named.filter((file) => !files.includes(file)), "missing files").toEqual([]);
    expect(files.filter((file) => !named.includes(file)), "unused files").toEqual([]);
  });

  it("records where each file comes from", () => {
    const credits = JSON.parse(readFileSync(resolve(FOLDER, "credits.json"), "utf8")) as {
      readonly sharedWithLanding: { readonly files: readonly string[] };
      readonly marks: Readonly<Record<string, { readonly source: string }>>;
    };
    expect([...credits.sharedWithLanding.files, ...Object.keys(credits.marks)].sort()).toEqual(files);
  });

  it("treats a shared file the same way for every service", () => {
    const uses = new Set(Object.values(BRANDS).map((brand) => JSON.stringify(brand)));
    expect(uses.size).toBe(named.length);
  });

  it.each(files)("%s.svg draws on its own inside an image", (file) => {
    const svg = readFileSync(resolve(FOLDER, `${file}.svg`), "utf8");
    expect(svg).toMatch(/<svg[^>]*\sxmlns="http:\/\/www\.w3\.org\/2000\/svg"/);
    expect(svg).toMatch(/<svg[^>]*\sviewBox="/);
    // An image runs no script and loads nothing outside its own file.
    expect(svg).not.toMatch(/<script|<foreignObject|<image|href="(?!#)|url\((?!["']?#)|@import/i);
  });

  it.each(files.filter((file) => named.includes(file)))("%s.svg shows on day and night surfaces", (file) => {
    const colors = paints(readFileSync(resolve(FOLDER, `${file}.svg`), "utf8"));
    const brand: BrandMark = Object.values(BRANDS).find((entry) => entry.file === file)!;
    if (brand.mono) {
      expect(colors.filter((color) => !isNeutral(color)), "a mark with colour must not be inverted").toEqual([]);
      return;
    }
    // Low bar: this catches a mark that disappears, such as a black one missing `mono`.
    for (const mode of ["light", "dark"] as const) {
      const surface = mode === "dark" && brand.plate ? "#FFFFFF" : DEFAULT_COLORS[mode].card;
      const best = Math.max(...colors.map((color) => contrastRatio(color, surface)));
      expect(best, `${mode}: ${colors.join(", ")}`).toBeGreaterThan(1.5);
    }
  });
});
