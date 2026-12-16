import { useUiTranslation } from "@/i18n/use-ui-translation";
import { Skeleton } from "@/components/ui/skeleton";

export function LoadingSkeleton() {
  useUiTranslation();
  return (
    <div className="space-y-3">
      {Array.from({ length: 3 }, (_, i) => (
        <Skeleton key={i} className="h-14 w-full rounded-xl" />
      ))}
    </div>
  );
}
