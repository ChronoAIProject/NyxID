import { useState } from "react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Textarea } from "@/components/ui/textarea";
import { useCreateGroupTask, useNyxBotGroupTasks, useUpdateGroupTask } from "@/hooks/use-nyxbot-groups";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { agentTitle } from "@/lib/assistant/nyxbot-labels";
import { automationInstant, browserTimezone, formatAutomationTime, localTime } from "@/lib/automation-time";
import { translateErrorMessage } from "@/lib/error-messages";
import type { AssistantGroup, AssistantGroupMember } from "@/schemas/assistant-nyxagent";
import type { CreateGroupTask, GroupTask } from "@/schemas/group-task";

function CreateTaskForm({ members, groupId, onDone }: { members: AssistantGroupMember[]; groupId: string; onDone: () => void }) {
  const { t } = useUiTranslation();
  const create = useCreateGroupTask(groupId);
  const form = useAppForm({ defaultValues: {
    assignees: [] as string[], reviewer: "", deliverables: "", criteria: "", due: "",
  } });
  // A retry after a lost HTTP response must reuse the request identity for the same contract.
  const [lastRequest, setLastRequest] = useState<{ contract: string; id: string }>();
  const timezone = browserTimezone();
  const assignees = form.watch("assignees");
  const reviewer = form.watch("reviewer");

  return <form className="space-y-3" onSubmit={form.handleSubmit(async (values) => {
    const deliverables = values.deliverables.split("\n").map((line) => line.trim()).filter(Boolean);
    if (!deliverables.length || !values.criteria.trim() || !values.assignees.length || !values.reviewer) return;
    try {
      const body: Omit<CreateGroupTask, "request_id"> = {
        assignee_agent_ids: values.assignees,
        reviewer_agent_id: values.reviewer,
        deliverables,
        completion_criteria: values.criteria.trim(),
        due_at: automationInstant(values.due, timezone),
        timezone,
      };
      const contract = JSON.stringify(body);
      const id = lastRequest?.contract === contract ? lastRequest.id : crypto.randomUUID();
      setLastRequest({ contract, id });
      await create.mutateAsync({ ...body, request_id: id });
      onDone();
    } catch (error) {
      form.setError("root", { message: translateErrorMessage(error instanceof Error ? error.message : String(error)) });
    }
  })}>
    <Label>{t("Deliverables (one per line)")}<Textarea required {...form.register("deliverables")} /></Label>
    <Label>{t("Completion criteria")}<Textarea required {...form.register("criteria")} /></Label>
    <fieldset className="space-y-1">
      <Label asChild><legend>{t("Assignees")}</legend></Label>
      {members.filter((member) => member.kind === "specialist").map((member) => <Label key={member.id} className="flex items-center gap-2">
        <input type="checkbox" value={member.id} checked={assignees.includes(member.id)}
          disabled={member.id === reviewer}
          onChange={(e) => form.setValue("assignees", e.target.checked ? [...assignees, member.id] : assignees.filter((id) => id !== member.id))} />
        {agentTitle(member)}
      </Label>)}
    </fieldset>
    <Label>{t("Independent reviewer")}
      <NativeSelect required {...form.register("reviewer")}>
        <option value="">{t("Select reviewer")}</option>
        {members.filter((member) => !assignees.includes(member.id)).map((member) =>
          <option key={member.id} value={member.id}>{agentTitle(member)}</option>)}
      </NativeSelect>
    </Label>
    <Label>{t("Deadline ({{timezone}})", { timezone })}<Input type="datetime-local" required {...form.register("due")} /></Label>
    {form.formState.errors.root?.message && <p role="alert">{form.formState.errors.root.message}</p>}
    <div className="flex gap-2">
      <Button type="submit" disabled={create.isPending || !assignees.length || !reviewer || !form.watch("deliverables").trim() || !form.watch("criteria").trim()}>{t("Create group task")}</Button>
      <Button type="button" variant="ghost" onClick={onDone}>{t("Cancel")}</Button>
    </div>
  </form>;
}

function TaskCard({ task, members }: { task: GroupTask; members: AssistantGroupMember[] }) {
  const { t } = useUiTranslation();
  const update = useUpdateGroupTask(task.group_id, task.id);
  const [editing, setEditing] = useState(false);
  const form = useAppForm({ defaultValues: { due: "" } });
  const name = (id: string) => {
    const member = members.find((entry) => entry.id === id);
    return member ? agentTitle(member) : id;
  };
  const terminal = task.status === "completed" || task.status === "cancelled";
  const states = {
    assigned: t("Waiting for deliveries"), awaiting_review: t("Awaiting independent review"),
    changes_requested: t("Changes requested"), stalled: t("Stalled"),
    completed: task.terminal_actor === "owner" ? t("Completed by owner") : t("Review approved"),
    cancelled: t("Cancelled"),
  };
  const outcome = {
    coordinator_admitted: t("Coordinator asked to follow up"),
    budget_exhausted: t("Deadline check reached the budget limit"),
    unavailable: t("Coordinator unavailable at the deadline"),
  };
  return <article className="space-y-2 rounded-lg border border-border p-3">
    <ul className="list-inside list-disc font-medium">{task.deliverables.map((item, index) => <li key={index}>{item}</li>)}</ul>
    <p>{task.completion_criteria}</p>
    <p className="font-medium">{states[task.status]}</p>
    <ul className="text-14 text-muted-foreground">
      {task.assignees.map(({ agent_id, delivery_message_id }) => <li key={agent_id}>{delivery_message_id
        ? t("{{agent}} · Delivery received", { agent: name(agent_id) })
        : t("{{agent}} · Delivery pending", { agent: name(agent_id) })}</li>)}
    </ul>
    <p>{t("Reviewer · {{agent}}", { agent: name(task.reviewer_agent_id) })}</p>
    <p>{t("Coordinator · {{agent}}", { agent: name(task.coordinator_agent_id) })}</p>
    <p>{t("Deadline · {{time}} ({{timezone}})", { time: formatAutomationTime(task.due_at, task.timezone), timezone: task.timezone })}</p>
    <p>{task.deadline_disposition ? outcome[task.deadline_disposition] : terminal ? t("No further deadline check") : t("One deadline check scheduled")}</p>
    <p className="text-13 text-muted-foreground">{t("Updated {{time}}", { time: formatAutomationTime(task.updated_at, task.timezone) })}</p>
    {!terminal && <div className="flex flex-wrap gap-2">
      {!task.deadline_checked_at && !editing && <Button size="sm" variant="outline" onClick={() => {
        form.reset({ due: localTime(task.due_at, task.timezone) });
        setEditing(true);
      }}>{t("Edit deadline")}</Button>}
      <Button size="sm" variant="outline" disabled={update.isPending} onClick={() => update.mutate({ action: "complete" })}>{t("Mark complete")}</Button>
      <Button size="sm" variant="ghost" disabled={update.isPending} onClick={() => update.mutate({ action: "cancel" })}>{t("Cancel task")}</Button>
    </div>}
    {editing && !terminal && !task.deadline_checked_at && <form className="flex flex-wrap items-end gap-2" onSubmit={form.handleSubmit(async ({ due }) => {
      try {
        await update.mutateAsync({ due_at: automationInstant(due, task.timezone), timezone: task.timezone });
        setEditing(false);
      } catch (error) {
        form.setError("root", { message: translateErrorMessage(error instanceof Error ? error.message : String(error)) });
      }
    })}>
      <Label>{t("Deadline ({{timezone}})", { timezone: task.timezone })}<Input type="datetime-local" required {...form.register("due")} /></Label>
      <Button size="sm" type="submit" disabled={update.isPending}>{t("Save")}</Button>
      <Button size="sm" type="button" variant="ghost" onClick={() => setEditing(false)}>{t("Cancel")}</Button>
    </form>}
    {(update.error || form.formState.errors.root) && <p role="alert">{form.formState.errors.root?.message ?? translateErrorMessage(update.error?.message ?? "")}</p>}
  </article>;
}

export function GroupDeadlineTasks({ group, eligibleMembers, onClose }: { group: AssistantGroup; eligibleMembers: AssistantGroupMember[]; onClose: () => void }) {
  const { t } = useUiTranslation();
  const query = useNyxBotGroupTasks(group.id);
  const [creating, setCreating] = useState(false);
  const openTasks = query.data?.filter((task) => task.status !== "completed" && task.status !== "cancelled").length;
  return <Dialog open onOpenChange={(open) => { if (!open) onClose(); }}>
    <DialogContent>
      <DialogHeader>
        <DialogTitle>{t("Group tasks")}</DialogTitle>
        <DialogDescription>{t("Use Create group task to schedule a deadline mentioned in chat. Each task gets one deadline check.")}</DialogDescription>
      </DialogHeader>
      {query.error && <p role="alert">{translateErrorMessage(query.error.message)}</p>}
      {query.isLoading && <p>{t("Loading…")}</p>}
      {creating ? <CreateTaskForm members={eligibleMembers} groupId={group.id} onDone={() => setCreating(false)} /> : <>
        <Button disabled={eligibleMembers.length < 2} onClick={() => setCreating(true)}>{t("Create group task")}</Button>
        {eligibleMembers.length < 2 && <p>{t("Add an owned specialist and a different group member to review its work.")}</p>}
        {openTasks !== undefined && <p>{t("Open tasks · {{number}}", { number: openTasks })}</p>}
        {query.data?.map((task) => <TaskCard key={task.id} task={task} members={group.members} />)}
      </>}
    </DialogContent>
  </Dialog>;
}
