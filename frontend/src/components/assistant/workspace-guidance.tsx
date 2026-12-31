import { useId, useState, type ReactNode } from "react";
import { AssistantButton } from "@/components/assistant/ui/button";
import { ComposerSurface } from "@/components/assistant/composer-surface";
import { ASSISTANT_BOX } from "@/components/assistant/ui/surfaces";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Label } from "@/components/ui/label";
import { Textarea } from "@/components/ui/textarea";
import { useWorkspaceChange, type Board } from "@/hooks/use-assistant-workspaces";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import type { Item, WorkspaceMessage } from "@/schemas/assistant_workspaces";

type Props = {
  board: Board;
  item: Item;
  agent?: string;
  closed: boolean;
  hasAgent: boolean;
  runningHere: boolean;
  recipients: { id: string; name: string }[];
  more: ReactNode;
  onGuidance: (message: WorkspaceMessage) => void;
  problem: (error: unknown) => string;
};

export function WorkspaceReply({ board, item, agent, closed, hasAgent, runningHere, onGuidance, problem, recipients, more }: Props) {
  const { t } = useUiTranslation();
  const hint = useId();
  const submit = useWorkspaceChange(board, { onGuidance });
  const form = useAppForm({ defaultValues: { text: "", recipients: [] as string[] } });
  const [dialog, setDialog] = useState(false);
  // Pin the choice when editing begins. A stream update must never retarget a draft.
  const [choice, choose] = useState<string>();
  const run = !closed && item.status === "working" ? item.guidance?.run : undefined;
  const mode = choice ?? run ?? "comment";
  const comment = mode === "comment";
  const code = submit.error instanceof ApiError ? submit.error.errorResponse.error : undefined;
  const ended = !comment && (mode !== run || code === "guidance_ended" || code === "invalid_state");
  const text = form.watch("text");
  const limit = comment ? 20000 : 8000;
  const tooLong = Array.from(closed ? text : text.trim()).length > limit;
  const busy = submit.isPending;

  function select(next: string) {
    submit.reset();
    choose(next);
  }
  function close() {
    form.reset();
    submit.reset();
    choose(undefined);
    setDialog(false);
  }
  const selected = form.watch("recipients");
  const unavailable = comment && selected.length > 0 && (!item.can_mention_agents ||
    selected.some(id => !recipients.some(a => a.id === id)));
  const send = form.handleSubmit(({ text }) => {
    if (!text.trim() || tooLong || ended || busy) return;
    const draft = { item: item.id, text: closed ? text : text.trim() };
    if (unavailable) return;
    submit.mutate(comment ? { ...draft, kind: "comment", mentioned_agents: selected.length ? selected : undefined } : { ...draft, kind: "guidance", run: mode }, {
      onSuccess: close,
    });
  });
  const commentTitle = t("Add comment");
  const commentHint = closed ? t("This work is finished. Agents won't act on new comments.")
    : runningHere ? t("The agent reads this before it hands in its result.")
    : hasAgent ? t("The agent reads this when it continues.")
    : t("People and later runs can read this comment.");
  const content = <form className="space-y-3" onSubmit={send}>
    {run && !dialog && !ended && <fieldset className="flex min-w-0 flex-wrap gap-x-5 gap-y-2" disabled={busy}>
      <Label asChild><legend className="sr-only">{t("Who should read this?")}</legend></Label>
      {([[run, t("Tell the agent now")], ["comment", t("Comment")]] as const).map(([value, label]) =>
        <Label key={value} className="flex min-h-8 cursor-pointer items-center gap-2 text-foreground">
          <input type="radio" name="destination" className="size-4 accent-violet-deep"
            checked={mode === value} onChange={() => select(value)} />
          {label}
        </Label>)}
    </fieldset>}
    {!ended && !dialog && <p id={hint} className="type-secondary text-text-secondary">
      {comment ? commentHint : t("The agent reads this while it works.")}
    </p>}
    {unavailable && <p role="alert" className="type-secondary text-destructive">
      {t("Check the selected agents before posting this comment.")}
    </p>}
    {comment && (item.can_mention_agents || selected.length > 0) && <details className="space-y-2">
      <summary className="cursor-pointer type-secondary-emphasis">{closed ? t("Mentions") : t("For agents")} · {selected.length}</summary>
      <p className="type-secondary text-muted-foreground">{t("Only agents with access to this work can be named. A comment does not start a reply or interrupt a run.")}</p>
      <div className="max-h-48 overflow-y-auto">
        {recipients.map(a => <Label key={a.id} className="flex min-h-9 items-center gap-2 text-foreground">
          <input type="checkbox" checked={selected.includes(a.id)}
            disabled={busy || (!selected.includes(a.id) && selected.length >= 20)}
            onChange={e => form.setValue("recipients", e.target.checked ? [...selected, a.id] : selected.filter(id => id !== a.id))} />
          <bdi>{a.name}</bdi>
        </Label>)}
        {more}
      </div>
      {!!selected.length && <Button type="button" size="sm" variant="ghost" disabled={busy}
        onClick={() => form.setValue("recipients", [])}>{t("Clear selection")}</Button>}
    </details>}
    <Label className="grid gap-2 [overflow-wrap:anywhere]">
      <span>{comment ? t("Comment") : ended ? t("Your message") : t("Message for {{name}}", { name: agent })}</span>
      <ComposerSurface className="has-[[aria-invalid=true]]:border-destructive">
        <Textarea {...form.register("text", { onChange: () => choose(mode) })}
          className="block min-h-16 border-0 bg-transparent px-1 py-1 shadow-none focus-visible:ring-0"
          aria-describedby={!dialog && !ended ? hint : undefined}
          readOnly={busy} required aria-invalid={tooLong} />
      </ComposerSurface>
    </Label>
    {tooLong && <p role="alert" className="type-secondary text-destructive">
      {t("Use at most {{limit}} characters.", { limit })}
    </p>}
    {ended && !busy ? <p role="alert" className="type-secondary text-text-secondary">
      {item.status === "working" && !run
        ? t("The agent can’t receive messages right now. You can post a comment instead.")
        : t("This run has ended. You can post your message as a comment.")}
    </p> : submit.isError && <p role="alert" className="type-secondary text-destructive">
      {!comment && code === "refused" ? t("You don’t have permission to message this agent.")
        : !comment && code === "limit_messages" ? t("This work has reached its message limit. The agent will keep working.")
          : problem(submit.error)}
    </p>}
    <div className="flex flex-wrap justify-end gap-2">
      {(dialog || ended) && <Button type="button" variant="ghost" disabled={busy} onClick={close}>{t("Back")}</Button>}
      {ended ? <AssistantButton key="switch" type="button" disabled={busy} onClick={() => select("comment")}>
        {t("Use as comment")}
      </AssistantButton> : <AssistantButton type="submit" disabled={busy || !text.trim() || tooLong || unavailable} isLoading={busy}>
        {comment ? commentTitle : t("Send message")}
      </AssistantButton>}
    </div>
  </form>;

  if (!dialog && (run || choice)) return <div className={`${ASSISTANT_BOX} p-4`}>{content}</div>;
  return <Dialog open={dialog} onOpenChange={open => { if (!open && !busy) close(); }}>
    {closed && !dialog && <p className="type-secondary text-text-secondary">{commentHint}</p>}
    <Button onClick={() => { choose("comment"); setDialog(true); }}>{commentTitle}</Button>
    <DialogContent>
      <DialogHeader>
        <DialogTitle>{commentTitle}</DialogTitle>
        <DialogDescription>{commentHint}</DialogDescription>
      </DialogHeader>
      {content}
    </DialogContent>
  </Dialog>;
}
