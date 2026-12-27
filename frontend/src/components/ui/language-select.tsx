import { ChevronDown } from "lucide-react";
import { LANGUAGES } from "@/i18n/language";
import { useAppTranslation } from "@/i18n/use-app-translation";
import { cn } from "@/lib/utils";

export function LanguageSelect({ id, className }: {
  readonly id?: string;
  readonly className?: string;
}) {
  const { t, i18n } = useAppTranslation();
  return (
    <div className={cn("relative w-fit max-w-full", className)}>
      <select
        id={id}
        aria-label={id ? undefined : t("Language")}
        value={i18n.language}
        onChange={(event) => void i18n.changeLanguage(event.target.value)}
        className="min-h-control h-9 w-full appearance-none rounded-md border border-input bg-background py-1.5 pl-3 pr-9 text-12 text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        {LANGUAGES.map((language) => (
          <option key={language.code} value={language.code} lang={language.code}>
            {language.label}
          </option>
        ))}
      </select>
      <ChevronDown
        aria-hidden="true"
        className="pointer-events-none absolute right-3 top-1/2 size-3.5 -translate-y-1/2 text-text-tertiary"
      />
    </div>
  );
}
