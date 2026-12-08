import { translateUi } from "@/i18n/use-ui-translation";
import { Button } from "@/components/ui/button";

/** No account data is rendered until the server confirms the session. */
export function SessionRestore({ failed, retrying, onRetry }: {
  readonly failed: boolean;
  readonly retrying: boolean;
  readonly onRetry: () => void;
}) {
  return (
    <main className="flex min-h-dvh items-center justify-center bg-background text-foreground" data-session-restore>
      <div className="space-y-4 p-8 text-center">
        <p role={failed ? "alert" : "status"}>{translateUi(failed ? "Your session cannot be verified right now." : "Loading NyxID…")}</p>
        {failed && <Button disabled={retrying} onClick={onRetry}>{translateUi("Try again")}</Button>}
      </div>
    </main>
  );
}
