import { useId, useState, type ReactNode } from "react";
import { useFieldArray } from "react-hook-form";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Textarea } from "@/components/ui/textarea";
import { useWorkspaceChange, type Board } from "@/hooks/use-assistant-workspaces";
import { useUiTranslation, translateUi } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import type { Action, Item } from "@/schemas/assistant_workspaces";
import { isClosed } from "./workspace-board/model";

export function deliveryText(result: string | undefined, t = translateUi, item?: Item) {
  if (item && (isClosed(item) || item.waiting_for?.type === "decision")) return;
  switch (result) {
    case "effect:woken": return t("The agent can continue now with the new text.");
    case "effect:told": return t("The agent was sent the new text.");
    case "effect:restarted": return t("The agent started again with the new text.");
    case "effect:next_start": return t("The new text was saved.");
  }
}

type Edit = Extract<Action, { kind: "edit_work" }>;

function fields(item: Item) {
  return { title: item.title, goal: item.goal, criteria: item.acceptance_criteria.map(text => ({ text })),
    // An agent in the middle of its work can treat a message as a remark. A new start makes the new text its assignment.
    restart: item.edit_work === "active" };
}

const sameText = (a: Item, b: Pick<Item, "title" | "goal" | "acceptance_criteria">) => a.title === b.title && a.goal === b.goal &&
  a.acceptance_criteria.length === b.acceptance_criteria.length && a.acceptance_criteria.every((v, i) => v === b.acceptance_criteria[i]);

export function WorkspaceEdit({ board, item, allowed, notice, problem }: {
  board: Board; item: Item; allowed: boolean; notice?: ReactNode; problem: (error: unknown) => string;
}) {
  const { t } = useUiTranslation();
  const [open, setOpen] = useState(false);
  const [start, setStart] = useState<Item>();
  const [unconfirmed, setUnconfirmed] = useState<Edit>();
  const [recovery, setRecovery] = useState<"review" | { action: Edit; outcome: "unknown" | "not_told" | "cannot_hear" }>();
  const warningId = useId();
  const opened = start && !recovery && sameText(item, start) ? item : start;
  const submit = useWorkspaceChange(board);
  const form = useAppForm({ defaultValues: fields(item) });
  const criteria = useFieldArray({ control: form.control, name: "criteria" });
  const draft = form.watch();
  const list = draft.criteria.map(row => row.text);
  const titleChanged = draft.title !== opened?.title;
  const titleOnly = !!(item.step || item.contract);
  const goalChanged = !titleOnly && draft.goal !== opened?.goal;
  const listChanged = !titleOnly && (list.length !== opened?.acceptance_criteria.length || list.some((v, i) => v !== opened.acceptance_criteria[i]));
  const valid = !!draft.title.trim() && [...draft.title].length <= 200 && (titleOnly ||
    (!!draft.goal.trim() && [...draft.goal].length <= 20000 && list.every(text => text.trim() && [...text].length <= 1000)));
  const matchesDraft = sameText(item, { title: draft.title, goal: draft.goal, acceptance_criteria: list });
  const retry = recovery === "review" ? undefined : recovery;
  if (retry && item.revision !== retry.action.revision && !matchesDraft) {
    setRecovery("review");
  } else if (!recovery && submit.isError && unconfirmed && opened && item.revision &&
      item.revision > unconfirmed.revision && matchesDraft && sameText(item, { ...opened, ...unconfirmed })) {
    setRecovery({ action: unconfirmed, outcome: "unknown" });
  }
  const failed = submit.isError && submit.variables?.kind === "edit_work" && submit.variables.revision === opened?.revision;
  const stale = !submit.isPending && (item.revision !== opened?.revision || recovery === "review");
  const restart = retry ? retry.action.restart : !titleOnly && opened?.edit_work === "active" && draft.restart;
  const cannotHear = retry?.outcome === "cannot_hear";
  const changed = titleChanged || goalChanged || listChanged;
  const canSubmit = allowed && valid && !stale && !submit.isPending;
  const restartSaved: Edit | undefined = !changed && restart && opened?.accepts_guidance === false && opened.revision
    ? { kind: "edit_work", item: item.id, revision: opened.revision, goal: opened.goal, restart: true }
    : undefined;

  function close() {
    setOpen(false);
    setStart(undefined);
  }
  function send(action: Edit) {
    submit.mutate(action, {
      onError: error => {
        if (!(error instanceof ApiError) || !error.status || error.status === 408 || error.status >= 500) {
          setUnconfirmed(action);
        } else {
          if (error.status === 412) setRecovery("review");
          const temporary = error.status === 429 || (error.status === 409 && error.errorResponse.error === "idempotency_in_flight");
          if (!temporary || JSON.stringify(action) !== JSON.stringify(unconfirmed)) setUnconfirmed(undefined);
        }
      },
      onSuccess: outcome => {
        if (titleOnly) close();
        else if (outcome === "cannot_hear") setRecovery({ action: { ...action, restart: true }, outcome });
        else if (outcome === "not_told") setRecovery({ action, outcome });
        else close();
      },
    });
  }
  const confirm = form.handleSubmit(() => {
    if (!changed || !canSubmit || !opened?.revision) return;
    send({ kind: "edit_work", item: item.id, revision: opened.revision,
      ...(titleChanged && { title: draft.title }), ...(goalChanged && { goal: draft.goal }),
      ...(listChanged && { acceptance_criteria: list }), ...(restart && { restart: true }) });
  });
  function keepChanges() {
    const latest = fields(item);
    form.reset({ title: titleChanged ? draft.title : latest.title, goal: goalChanged ? draft.goal : latest.goal,
      criteria: listChanged ? draft.criteria : latest.criteria, restart: item.edit_work === "active" && draft.restart });
    submit.reset();
    setUnconfirmed(undefined);
    setRecovery(undefined);
    setStart(item);
  }
  const delivered = deliveryText(submit.data, t, item);
  return <Dialog open={open} onOpenChange={next => {
    if (submit.isPending) return;
    if (!next && cannotHear) return close();
    // Escape or a click beside the dialog keeps a draft. Only Back drops it.
    if (next && (!start || !changed)) {
      submit.reset();
      form.reset(fields(item));
      setUnconfirmed(undefined);
      setRecovery(undefined);
      setStart(item);
    }
    setOpen(next);
  }}>
    {!open && delivered && <p role="status" className="type-secondary">{delivered}</p>}
    {allowed && <DialogTrigger asChild><Button size="sm" variant="ghost">{t("Edit")}</Button></DialogTrigger>}
    <DialogContent className={retry ? undefined : "md:max-w-3xl"}>
      <DialogHeader>
        <DialogTitle>{t("Edit work")}</DialogTitle>
        <DialogDescription role={cannotHear ? "alert" : undefined}>{cannotHear
          ? t("The new text was saved. This agent can’t take messages while it works. It will keep using the old text unless you start again.")
          : titleOnly ? t("Title") : restart ? t("The agent stops and starts again with the new text.")
          : opened?.edit_work === "paused" ? t("A restart may wake the agent. Otherwise, it gets the new text on its next run.")
          : opened?.edit_work !== "active" || opened.accepts_guidance === false ? t("The next run uses the new text.")
          : opened.guidance ? t("The agent will get the new text and continue working.")
          : t("If the agent can’t take messages now, it gets the new text on its next run.")}</DialogDescription>
      </DialogHeader>
      {notice}
      {retry ? <>
        {!cannotHear && <p role="alert">{retry.outcome === "not_told" ? t("The text was saved, but the agent wasn’t told.")
          : t("The text matches your draft. We couldn’t confirm your save or whether the agent got it.")}</p>}
        <DialogFooter>
          {!cannotHear && <Button variant="ghost" disabled={submit.isPending} onClick={close}>{t("Close")}</Button>}
          <Button variant="primary" disabled={!allowed || submit.isPending} onClick={() => send(retry.action)}>
            {restart ? t("Start again with the new text") : t("Tell the agent again")}
          </Button>
        </DialogFooter>
      </> : <form className="space-y-4" onSubmit={event => void confirm(event)}>
        {!allowed && !notice && <p role="alert" className="type-secondary text-destructive">{t("This action is unavailable at the current stage of work.")}</p>}
        {allowed && (failed || stale) && <p role="alert" className="type-secondary text-destructive">
          {stale ? t("The work changed. Review the latest version before trying again.") : problem(submit.error)}
        </p>}
        <div className={stale ? "grid gap-4 sm:grid-cols-2" : undefined}>
          <fieldset disabled={submit.isPending} className="min-w-0 space-y-3">
            {stale && <Label asChild><legend>{t("Your draft")}</legend></Label>}
            <Label className="block space-y-1"><span>{t("Title")}</span><Input required {...form.register("title")} /></Label>
            {!titleOnly && <>
            <Label className="block space-y-1"><span>{t("Goal")}</span><Textarea required rows={10} {...form.register("goal")} /></Label>
            <p className="type-secondary-emphasis">{t("Acceptance criteria")}</p>
            {criteria.fields.map((row, i) => <div key={row.id} className="flex items-start gap-2">
              <Textarea required rows={2} aria-label={t("Criterion {{number}}", { number: i + 1 })} className="min-h-16" {...form.register(`criteria.${i}.text`)} />
              <Button type="button" size="sm" variant="ghost" aria-label={t("Remove criterion {{number}}", { number: i + 1 })}
                onClick={() => criteria.remove(i)}>{t("Remove")}</Button>
            </div>)}
            <Button type="button" size="sm" disabled={list.length >= 50} onClick={() => criteria.append({ text: "" })}>{t("Add criterion")}</Button>
            {opened?.edit_work === "active" && <div className="space-y-1">
              <Label className="flex items-center gap-2">
                <input type="checkbox" {...form.register("restart")} aria-describedby={opened.accepts_guidance === false ? warningId : undefined} />
                {t("Start again with the new text")}
              </Label>
              {opened.accepts_guidance === false && <p id={warningId} className="type-secondary text-warning">
                {t("This agent can’t take messages while it works. Start again to use the new text now.")}
              </p>}
            </div>}
            </>}
            {!valid && <p className="type-secondary text-destructive">{titleOnly ? t("Enter a valid value.") : t("Use 1–200 characters for the title, 1–20,000 for the goal and 1–1,000 for each criterion.")}</p>}
          </fieldset>
          {stale && item.revision !== opened?.revision && <section className="min-w-0 space-y-3 whitespace-pre-wrap break-words rounded-lg bg-muted p-3 type-body">
            <h3 className="type-body-strong">{t("Latest version")}</h3>
            <p>{item.title}</p><p>{item.goal}</p>
            <ul className="list-inside list-disc">{item.acceptance_criteria.map((text, i) => <li key={i}>{text}</li>)}</ul>
            {allowed && <Button type="button" size="sm" onClick={keepChanges}>{t("Keep my changes")}</Button>}
          </section>}
        </div>
        <DialogFooter>
          <Button type="button" variant="ghost" disabled={submit.isPending} onClick={close}>{t("Back")}</Button>
          {restartSaved && <Button type="button" variant="primary" disabled={!canSubmit} onClick={() => send(restartSaved)}>
            {t("Start again with the saved text")}
          </Button>}
          <Button type="submit" variant="primary" disabled={!canSubmit || !changed}>{t("Save")}</Button>
        </DialogFooter>
      </form>}
    </DialogContent>
  </Dialog>;
}
