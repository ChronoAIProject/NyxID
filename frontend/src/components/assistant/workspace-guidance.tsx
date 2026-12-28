import { useId, useState } from "react";
import { AssistantButton } from "@/components/assistant/ui/button";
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
  onGuidance: (message: WorkspaceMessage) => void;
  problem: (error: unknown) => string;
};

export function WorkspaceReply({ board, item, agent, onGuidance, problem }: Props) {
  const { t } = useUiTranslation();
  const hint = useId();
  const submit = useWorkspaceChange(board, { onGuidance });
  const form = useAppForm({ defaultValues: { text: "" } });
  const [dialog, setDialog] = useState(false);
  // Pin the choice when editing begins. A stream update must never retarget a draft.
  const [choice, choose] = useState<string>();
  const run = item.status === "working" ? item.guidance?.run : undefined;
  const mode = choice ?? run ?? "comment";
  const comment = mode === "comment";
  const code = submit.error instanceof ApiError ? submit.error.errorResponse.error : undefined;
  const ended = !comment && (mode !== run || code === "guidance_ended" || code === "invalid_state");
  const text = form.watch("text").trim();
  const limit = comment ? 20000 : 8000;
  const tooLong = Array.from(text).length > limit;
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
  const send = form.handleSubmit(({ text }) => {
    if (!text.trim() || tooLong || ended || busy) return;
    const draft = { item: item.id, text: text.trim() };
    submit.mutate(comment ? { ...draft, kind: "comment" } : { ...draft, kind: "guidance", run: mode }, {
      onSuccess: close,
    });
  });
  const commentTitle = t("Add comment");
  const commentHint = item.status === "working"
    ? t("People and later runs read this. The agent that is working now does not.")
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
    <Label className="grid gap-2 [overflow-wrap:anywhere]">
      <span>{comment ? t("Comment") : ended ? t("Your message") : t("Message for {{name}}", { name: agent })}</span>
      <Textarea {...form.register("text", { onChange: () => choose(mode) })}
        aria-describedby={!dialog && !ended ? hint : undefined}
        readOnly={busy} required aria-invalid={tooLong} />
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
      </AssistantButton> : <AssistantButton type="submit" disabled={busy || !text || tooLong} isLoading={busy}>
        {comment ? commentTitle : t("Send message")}
      </AssistantButton>}
    </div>
  </form>;

  if (!dialog && (run || choice)) return <div className={`${ASSISTANT_BOX} p-4`}>{content}</div>;
  return <Dialog open={dialog} onOpenChange={open => { if (!open && !busy) close(); }}>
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
