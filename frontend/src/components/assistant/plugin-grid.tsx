import { useEffect, useId, useRef, type ReactNode } from "react";
import { Search } from "lucide-react";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { AssistantButton } from "./ui/button";
import { ASSISTANT_QUIET_BOX } from "./ui/surfaces";

export function PageEnd({ more, load }: { readonly more: boolean; readonly load: () => void }) {
  useUiTranslation();
  const ref = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    const button = ref.current;
    if (!button || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(([entry]) => {
      if (entry?.isIntersecting) {
        observer.disconnect();
        load();
      }
    }, { rootMargin: "0px 0px 320px" });
    observer.observe(button);
    return () => observer.disconnect();
  }, [more, load]);

  return more ? (
    <AssistantButton ref={ref} variant="quiet" className="mx-auto mt-3.5 flex" onClick={load}>
      {translateUi("Show more")}
    </AssistantButton>
  ) : (
    <p role="status" className="mt-3.5 text-center type-secondary text-faint">
      {translateUi("End of results")}
    </p>
  );
}

/** A section with a Host Grotesk heading and an optional faint count beside it. */
export function Section({
  title,
  count,
  label,
  children,
}: {
  readonly title: ReactNode;
  readonly count?: ReactNode;
  /** The region's accessible name when it should include the count. */
  readonly label?: string;
  readonly children: ReactNode;
}) {
  useUiTranslation();
  const id = useId();
  return (
    <section aria-labelledby={label ? undefined : id} aria-label={label}>
      <div className="mb-2.5 flex items-center gap-2">
        <h2 id={id} className="type-assistant-section text-foreground">
          {title}
        </h2>
        {/* Counts sit beside the heading in the text font, never inside it. */}
        {count !== undefined ? (
          <span className="type-meta tabular-nums text-faint">{count}</span>
        ) : null}
      </div>
      {children}
    </section>
  );
}

/** A dashed box for "nothing here" and "no matches". */
export function EmptyNote({ title, children }: { readonly title?: string; readonly children: ReactNode }) {
  useUiTranslation();
  // The same dashed box as every other assistant empty state.
  return (
    <div className={ASSISTANT_QUIET_BOX}>
      {title ? <p className="type-secondary-emphasis text-foreground">{title}</p> : null}
      <p className="type-secondary text-muted-foreground">{children}</p>
    </div>
  );
}

/** A search box at the top of the section it filters ("Find an app", "Skill library"). */
export function PluginSearch({
  value,
  onChange,
  label,
  placeholder,
}: {
  readonly value: string;
  readonly onChange: (value: string) => void;
  readonly label: string;
  readonly placeholder: string;
}) {
  useUiTranslation();
  return (
    <div className="mb-3.5 flex h-[42px] items-center gap-2.5 rounded-full border border-line bg-field px-3.5 text-faint transition-[border-color,box-shadow] duration-150 focus-within:border-violet focus-within:shadow-[0_0_0_3px_color-mix(in_srgb,var(--color-violet)_22%,transparent)]">
      <Search aria-hidden className="size-4 shrink-0" />
      <input
        className="min-w-0 flex-1 bg-transparent text-15 text-foreground outline-none placeholder:text-faint"
        type="search"
        aria-label={label}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        placeholder={placeholder}
      />
    </div>
  );
}
