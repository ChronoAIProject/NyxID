import { WorkspaceText } from "./workspace-text";
import { useState } from "react";
import { MessagesSquare } from "lucide-react";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import { useWorkspacePages, type Board } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { message, type Actor } from "@/schemas/assistant_workspaces";
import { AssistantButton as Button } from "./ui/button";

type Props = {
  board: Board;
  item: { id: string; key: string; title: string };
  who: (person: Actor) => string;
  compact?: boolean;
};

export function WorkspaceMessages({ board, item, who, compact }: Props) {
  const [open, setOpen] = useState(false);
  const label = t("Messages on {{key}}", { key: item.key });
  return <Dialog open={open} onOpenChange={setOpen}>
    <DialogTrigger asChild>
      <button type="button" className="relative inline-flex shrink-0 items-center gap-1.5 rounded-full px-2 py-1 type-secondary-emphasis text-violet-deep hover:bg-overlay focus-visible:outline-2"
        aria-label={label} title={label}>
        <MessagesSquare className="size-4" aria-hidden />{!compact && t("View messages")}
      </button>
    </DialogTrigger>
    <DialogContent className="min-w-0 gap-4">
      <DialogHeader>
        <DialogTitle>{label}</DialogTitle>
        <DialogDescription className="break-words">{item.title}</DialogDescription>
      </DialogHeader>
      {open && <Conversation board={board} item={item} who={who} />}
    </DialogContent>
  </Dialog>;
}

// Load through the item permission check only while its dialog is open.
// Do not use an activity actor or a later assignee as the original recipient.
function Conversation({ board, item, who }: Props) {
  const query = useWorkspacePages({ ...board, view: "messages", item: item.id }, message, { staleTime: 0 });
  if (query.isPending || (query.isRefetching && !query.isFetchingNextPage)) return <p role="status">{t("Loading…")}</p>;
  if (query.isError) return <p role="alert">{t("Couldn’t load these messages.")} <Button variant="text" onClick={() => void query.refetch()}>{t("Retry")}</Button></p>;
  if (!query.rows.length && !query.hasNextPage) return <p className="type-secondary text-muted-foreground">{t("No messages yet.")}</p>;
  return <>
    <ol className="min-w-0 divide-y divide-hairline">
      {query.rows.map(m => <li key={m.id} className="min-w-0 space-y-1.5 py-3 [overflow-wrap:anywhere]">
        <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1 type-secondary">
          <span className="min-w-0 text-muted-foreground">
            <strong className="font-semibold text-foreground">{who(m.from)}</strong>{" → "}
            {m.to ? who({ type: "agent", id: m.to }) : t("Worker on this item")}
          </span>
          <time className="text-muted-foreground" dateTime={m.created_at}>{new Date(m.created_at).toLocaleString(getFormattingLocale(), { dateStyle: "medium", timeStyle: "short" })}</time>
        </div>
        <WorkspaceText text={m.text} />
      </li>)}
    </ol>
    {query.hasNextPage && <Button variant="quiet" disabled={query.isFetchingNextPage} onClick={() => void query.fetchNextPage()}>{t("Load more")}</Button>}
  </>;
}
