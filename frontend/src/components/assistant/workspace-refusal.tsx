import { retryWorkspaceRead } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { AssistantButton as Button } from "./ui/button";

export type RefusedRead = { error: unknown; isFetching: boolean; refetch: () => Promise<unknown> };

export function WorkspaceRefusal({ reads, problem }: { reads: RefusedRead[]; problem: (error: unknown) => string }) {
  if (reads.some(read => read.isFetching)) return <p role="status">{t("Loading…")}</p>;
  return <p role="alert">{problem(reads[0]!.error)}
    <Button variant="quiet" onClick={() => reads.forEach(retryWorkspaceRead)}>{t("Retry")}</Button>
  </p>;
}
