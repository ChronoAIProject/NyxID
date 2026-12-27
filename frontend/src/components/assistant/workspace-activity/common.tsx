import type { Board, WorkspacePages } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import type { Agent, Department, Item, member, workspace } from "@/schemas/assistant_workspaces";
import { AssistantButton as Button } from "../ui/button";

type Directory<T> = WorkspacePages & { rows: T[] };
export type Context = {
  settings?: React.ReactNode;
  board: Board;
  workspace: ReturnType<typeof workspace.parse>;
  organization?: string;
  me?: string | null;
  agents: Directory<Agent>;
  work: Directory<Item>;
  departments: Directory<Department>;
  members: Directory<ReturnType<typeof member.parse>>;
  problem: (error: unknown) => string;
};

type Load = Pick<WorkspacePages, "error" | "isError" | "isPending"> & { refetch: () => Promise<unknown> };

export function Feedback({ query, problem }: { query: Load; problem: Context["problem"] }) {
  if (query.isPending) return <p role="status">{t("Loading…")}</p>;
  if (!query.isError) return null;
  const err = query.error;
  const message = err instanceof ApiError && [400, 404].includes(err.status)
    ? t("This view isn’t available on this server yet.") : problem(err);
  return <p role="alert" className="flex flex-wrap items-center gap-2 type-secondary">
    {message}<Button variant="quiet" onClick={() => void query.refetch()}>{t("Retry")}</Button>
  </p>;
}

type Continuation = Pick<WorkspacePages, "isError" | "hasNextPage" | "isFetchingNextPage"> & {
  interrupted?: boolean;
  fetchNextPage: () => Promise<unknown>;
};

export function More({ query, label }: { query: Continuation; label: string }) {
  if (query.interrupted) return <p role="alert">{t("Some entries couldn’t be loaded.")}</p>;
  if (!query.hasNextPage || query.isError) return null;
  return <Button variant="quiet" isLoading={query.isFetchingNextPage}
    onClick={() => void query.fetchNextPage()}>{label}</Button>;
}
