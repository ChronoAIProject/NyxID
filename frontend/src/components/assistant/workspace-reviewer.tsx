import { useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { useItemAgents, useWorkspaceChange, type Board } from "@/hooks/use-assistant-workspaces";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import { translateErrorMessage } from "@/lib/error-messages";
import { DirectoryStatus } from "./workspace-departments";

type Props = {
  board: Board;
  item: string;
  revision: number;
  inReview: boolean;
  canReview: boolean;
  choices: (directory: ReturnType<typeof useItemAgents>) => { id: string; label: string; owner?: string }[];
  problem: (error: unknown, command: "reviewer") => string;
};

export function WorkspaceReviewer({ board, item, revision, inReview, canReview, choices, problem }: Props) {
  const { t } = useUiTranslation();
  const [openedAt, setOpenedAt] = useState<number>();
  const directory = useItemAgents(board, openedAt !== undefined ? item : undefined);
  const agents = openedAt === undefined ? [] : choices(directory);
  const submit = useWorkspaceChange(board);
  const form = useAppForm({ defaultValues: { reviewer: "" } });
  const choice = form.watch("reviewer");
  const agent = agents.find(a => a.id === choice);
  const valid = !!agent || (canReview && choice === "me") || (!inReview && choice === "none");
  // The own change arrives as a new revision before the dialog closes.
  const changed = !submit.isPending && openedAt !== undefined && openedAt !== revision;
  const confirm = form.handleSubmit(() => {
    if (!valid || changed || openedAt === undefined) return;
    submit.mutate({
      kind: "set_review", item, revision: openedAt,
      reviewer: agent ? { type: "agent", id: agent.id } : { type: choice === "me" ? "me" : "none" },
    }, {
      onSuccess: () => setOpenedAt(undefined),
      onError: error => {
        if (error instanceof ApiError && [403, 404, 409, 412].includes(error.status)) toast.error(translateErrorMessage(problem(error, "reviewer")));
      },
    });
  });
  return <Dialog open={openedAt !== undefined} onOpenChange={open => {
    if (submit.isPending) return;
    if (open) {
      submit.reset();
      form.reset();
    }
    setOpenedAt(open ? revision : undefined);
  }}>
    <DialogTrigger asChild><Button size="sm" variant="ghost">{t("Change reviewer")}</Button></DialogTrigger>
    <DialogContent>
      <DialogHeader>
        <DialogTitle>{t("Change reviewer")}</DialogTitle>
        <DialogDescription>{inReview
          ? t("The open review request is canceled and the new reviewer is asked. The round stays the same.")
          : t("The new reviewer checks the result when it is handed in.")}</DialogDescription>
      </DialogHeader>
      <form className="space-y-4" onSubmit={event => void confirm(event)}>
        <Label className="block space-y-2">
          <span>{t("Reviewer")}</span>
          <NativeSelect className="truncate" required {...form.register("reviewer")}>
            <option value="">{t("Choose an option")}</option>
            {agents.map(a => <option key={a.id} value={a.id}>{a.label}</option>)}
            {canReview && <option value="me">{t("Review it myself")}</option>}
            {!inReview && <option value="none">{t("No review")}</option>}
          </NativeSelect>
        </Label>
        {agent?.owner && <p className="type-secondary text-text-tertiary"><bdi>{agent.owner}</bdi></p>}
        <DirectoryStatus query={directory} kind="agents" />
        {(submit.isError || changed) && <p role="alert" className="type-secondary text-destructive">
          {submit.isError ? problem(submit.error, "reviewer") : t("The work changed. Review the latest version before trying again.")}
        </p>}
        <DialogFooter>
          <Button type="button" variant="ghost" disabled={submit.isPending} onClick={() => setOpenedAt(undefined)}>{t("Back")}</Button>
          <Button type="submit" variant="primary" disabled={submit.isPending || !valid || changed}>{t("Change reviewer")}</Button>
        </DialogFooter>
      </form>
    </DialogContent>
  </Dialog>;
}
