import type { translateUi } from "@/i18n/use-ui-translation";
import type { KeyServiceReview } from "@/schemas/assistant-nyxagent";

export function KeyServiceAccess({ services, t, compact = false }: {
  readonly services: readonly KeyServiceReview[];
  readonly t: typeof translateUi;
  readonly compact?: boolean;
}) {
  return (
    <ul className="divide-y divide-line border-y border-line">
      {services.map((service) => {
        const { name, slug, operations } = service;
        const excluded = service.read_only && operations.length === 0;
        return (
          <li key={slug} className="space-y-1 break-words py-2.5 type-body">
            <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
              <span className="min-w-0 font-medium text-foreground">
                {name || slug}
                {name && name.toLowerCase() !== slug.toLowerCase() &&
                  (!compact || services.some(other => other.slug !== slug && other.name === name)) && (
                  <span className="font-normal text-muted-foreground"> · {slug}</span>
                )}
              </span>
              <span className={excluded ? "text-muted-foreground" : "font-medium text-foreground"}>
                {excluded ? t("No access")
                  : service.all_operations ? t("All operations")
                    : service.read_only ? t("Read only") : t("Selected operations only")}
              </span>
            </div>
            {excluded || !service.has_known_operations ? (
              <p className="type-secondary text-muted-foreground">
                {t("Read-only access is unavailable. NyxID knows of no read operations for this service.")}
              </p>
            ) : null}
            {operations.length > 0 && (
              <details open={!service.read_only} className="type-secondary text-muted-foreground">
                <summary className="cursor-pointer">{t("View operations ({{total}})", { total: operations.length })}</summary>
                <ul className="mt-1 space-y-1">
                  {operations.map((operation) => <li key={operation}>{operation}</li>)}
                </ul>
              </details>
            )}
          </li>
        );
      })}
    </ul>
  );
}
