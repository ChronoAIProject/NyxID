import { WorkspaceText } from "./workspace-text";
import { departmentTree, type Branch } from "@/lib/assistant/department-tree";
import { appointment } from "@/lib/assistant/workspace-labels";
import { CreationNotice } from "./workspace-leadership";
import { WorkspaceAgentChat } from "./workspace-chat";
import { workspaceLimit } from "@/lib/assistant/workspace-limit";
import { useId, useState } from "react";
import { ChevronDown, Folder } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Textarea } from "@/components/ui/textarea";
import { useWorkspaceChange, type Board, type WorkspacePages as Pages } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { ApiError } from "@/lib/api-error";
import type { Action, Actor, Agent, Department } from "@/schemas/assistant_workspaces";

type Props = {
  board: Board;
  editable: boolean;
  departments: Pages & { rows: Department[] };
  agents: Pages & { rows: Agent[] };
  who: (actor: Actor) => string;
  owners?: Map<string, string>;
};
type Draft = { original?: Department; archive?: boolean };
const secondary = "type-secondary text-text-secondary";

function routingLabel(routing: Department["routing"]) {
  if (routing === "leader") return t("The lead chooses the worker.");
  if (routing === "open") return t("The first available agent takes the work.");
  return t("Assignment method unavailable.");
}

export function DepartmentRouting({ routing }: Pick<Department, "routing">) {
  return <p>{routingLabel(routing)}</p>;
}

function problem(error: unknown) {
  if (error instanceof ApiError) {
    const limit = workspaceLimit(error.errorResponse.error);
    if (limit) return limit;
    if (error.errorResponse.error === "already_exists") return t("A department already has this name.");
    if (error.errorResponse.error === "person_required") return t("Sign in again to continue.");
    if (error.errorResponse.error === "idempotency_in_flight") return t("This request is still in progress.");
    if (error.errorResponse.error === "limit_reached") return t("This workspace has reached a limit.");
    if (error.status === 400) return t("Check the department name, instructions, lead and agents.");
    if (error.status === 403) return t("You don’t have access to this workspace or action.");
    if (error.status === 404 || error.status === 409 || error.status === 412) return t("This department changed. Reopen it to review the latest version.");
    if (error.status === 429) return t("Too many requests. Wait a moment and try again.");
  }
  return t("Workspaces cannot be reached right now");
}

export function DirectoryStatus({ query, kind }: { query: Pages; kind: "departments" | "agents" }) {
  if (query.isPending) return <p role="status" className={secondary}>{t("Loading…")}</p>;
  const more = kind === "departments" ? t("Load more departments") : t("Load more agents");
  return <>
    {query.isError && <div role="alert" className={secondary}>
      {t("Some entries couldn’t be loaded.")}
      <Button type="button" size="sm" variant="ghost" onClick={() => void (query.isFetchNextPageError ? query.fetchNextPage() : query.refetch())}>{t("Retry")}</Button>
    </div>}
    {query.hasNextPage && !query.isError && <Button type="button" size="sm" variant="ghost"
      disabled={query.isFetchingNextPage} onClick={() => void query.fetchNextPage()}>{more}</Button>}
  </>;
}

function departmentAgents(department: Department) {
  return [...new Set([department.leader, ...department.members]
    .flatMap((p) => p?.type === "agent" ? [p.id] : []))];
}

export function Departments(props: Props) {
  const { departments, editable, who, agents } = props;
  // Capture the whole opening snapshot. A live refresh must never advance a draft's revision.
  const [draft, setDraft] = useState<Draft>();
  const loaded = new Set(agents.rows.map((a) => a.id));
  const ready = !departments.isPending && !departments.isError;
  const groups = departments.rows.map(source => ({
    id: source.id, name: source.name, source,
    lead: source.leader?.type === "agent" ? source.leader.id : undefined, agents: departmentAgents(source),
  }));
  const { roots } = departmentTree(groups, loaded);
  function renderDepartment({ department: { source: d }, label, rows, children }: Branch<typeof groups[number]>, depth: number) {
    const lead = !d.leader ? t("No leader") : d.leader.type === "unknown" ? t("Lead · Someone else")
      : d.leader.type === "agent" ? t("Lead · {{name}}", { name: who(d.leader) }) : t("Lead · A person");
    return <details key={d.id} className="group/department border-b border-hairline">
      <summary className="flex cursor-pointer list-none items-center gap-2 py-3">
        <Folder className="size-4 shrink-0 text-text-tertiary" />
        <span className="min-w-0 flex-1">
          <span className="block type-secondary-emphasis" title={d.name}>{label === d.name ? label : <><span aria-hidden>{label}</span><span className="sr-only">{d.name}</span></>}</span>
          <span className={secondary}>{d.state === "archived" ? t("Archived") : lead}</span>
        </span>
        <ChevronDown className="size-4 shrink-0 text-text-tertiary group-open/department:rotate-180" />
      </summary>
      <div className="space-y-2 pb-3">
        {d.description && <p className="whitespace-pre-wrap type-secondary">{d.description}</p>}
        {d.instructions && <div className="space-y-1">
          <p className="type-secondary-emphasis">{t("Instructions")}</p>
          <WorkspaceText text={d.instructions} className="type-secondary" />
        </div>}
        {d.state === "archived" && <p className={secondary}>{lead}</p>}
        <p className={secondary}>{routingLabel(d.routing)}</p>
        <div className={secondary}>
          <p className="type-secondary-emphasis">{t("Agents")}</p>
          {rows.length ? <ul className="mt-1 space-y-1">
            {rows.map(({ id, also }) => {
              const name = who({ type: "agent", id });
              return <li key={id}>{name}<WorkspaceAgentChat id={id} name={name} />
                {depth > 0 && d.leader?.type === "agent" && d.leader.id === id && also && <div className="text-text-tertiary">{t("Also in {{name}}", { name: also })}</div>}</li>;
            })}
          </ul> : <p>{t("No agents in this department.")}</p>}
          {rows.some(({ id }) => !loaded.has(id)) && <DirectoryStatus query={agents} kind="agents" />}
        </div>
        {editable && ready && d.state === "active" && d.routing !== "unknown" && <div className="flex flex-wrap gap-2">
          <Button size="sm" onClick={() => setDraft({ original: d })}>{t("Edit")}</Button>
          <Button size="sm" variant="ghost" onClick={() => setDraft({ original: d, archive: true })}>{t("Archive")}</Button>
        </div>}
      </div>
      {!!children.length && <div className={depth < 4 ? "border-l border-line pl-4" : ""}>
        {children.map(child => renderDepartment(child, depth + 1))}
      </div>}
    </details>;
  }
  return <section className="mb-6 space-y-2">
    <h2 className="type-section-heading">{t("Departments")}</h2>
    {editable && ready && <Button size="sm" onClick={() => setDraft({})}>{t("Create department")}</Button>}
    {ready && !departments.hasNextPage && !departments.rows.length && <p className={secondary}>{t("No departments yet.")}</p>}
    {roots.map(root => renderDepartment(root, 0))}
    <DirectoryStatus query={departments} kind="departments" />
    {draft && editable && <DepartmentDialog {...props} {...draft} close={() => setDraft(undefined)} />}
  </section>;
}

export function DepartmentDialog({ board, original, archive, departments, agents, who, owners, close }: Props & Draft & { close: () => void }) {
  const submit = useWorkspaceChange(board);
  const current = departments.rows.find((row) => row.id === original?.id);
  const stale = (original && (current?.revision !== original.revision || current.state !== "active")) ||
    (submit.error instanceof ApiError && submit.error.status === 412);
  const title = archive ? t("Archive department") : original ? t("Edit department") : t("Create department");
  const legacy = original && (original.leader?.type === "member" || original.members.some((p) => p.type === "member"));
  const instructionsHint = useId();
  const initial = original ? departmentAgents(original) : [];
  const form = useAppForm({ defaultValues: {
    name: original?.name ?? "", description: original?.description ?? "", instructions: original?.instructions ?? "",
    leader: original?.leader?.type === "agent" ? original.leader.id : "",
    members: initial, routing: original?.routing ?? "leader", replacePeople: false,
  } });
  const { name, leader, members: selected, description, instructions, routing, replacePeople } = form.watch();
  const tooLong = Array.from(instructions).length > 20_000;
  const { dirtyFields } = form.formState;
  // Keep the opening selection even when another directory page has not loaded.
  const choices = new Set(initial);
  const archived = new Set<string>();
  for (const a of agents.rows) {
    if (!a.supports?.includes("commands") && (a.state === "active" || a.state === "paused")) choices.add(a.id);
    else archived.add(a.id);
  }
  const roster = [...choices];
  const names = new Map(roster.map((id) => [id, who({ type: "agent", id })]));
  const counts = new Map<string, number>();
  for (const name of names.values()) counts.set(name, (counts.get(name) ?? 0) + 1);
  const label = (id: string) => {
    const name = names.get(id)!;
    return [name, counts.get(name)! > 1 && id.slice(-6),
      archived.has(id) && t("No longer eligible")].filter(Boolean).join(" · ");
  };
  const others = selected.filter((id) => id !== leader);
  const tooMany = (dirtyFields.members || dirtyFields.leader || replacePeople) && others.length > 200;
  const changingTeam = !original || dirtyFields.members || dirtyFields.leader || replacePeople;
  const missing = changingTeam && [...others, leader].some((id) => id && (!choices.has(id) || archived.has(id)));
  const appoint = leader && !archive && !missing && (!original || dirtyFields.leader)
    ? appointment(agents.rows.find(a => a.id === leader)) : undefined;
  function change(): Action | undefined {
    if (archive && original) return { kind: "archive_department", department: original.id, revision: original.revision };
    if (appoint?.blocked || !name.trim() || routing === "unknown" || tooMany || tooLong || missing) return;
    if (changingTeam && (!leader || (legacy && !replacePeople))) return;
    if (!original) return { kind: "create_department", grant: appoint?.grant, fields: {
      name: name.trim(), description, ...(instructions && { instructions }), leader, routing, members: others,
    } };
    const edits = {
      ...(dirtyFields.name && name.trim() !== original.name && { name: name.trim() }),
      ...(dirtyFields.description && { description }),
      ...(dirtyFields.instructions && { instructions }),
      ...(dirtyFields.leader && { leader }),
      ...(dirtyFields.routing && { routing }),
      ...((dirtyFields.members || replacePeople) && { members: others }),
    };
    if (!Object.keys(edits).length) return;
    return { kind: "edit_department", grant: appoint?.grant, department: original.id, revision: original.revision, fields: edits };
  }
  const action = stale || departments.isError ? undefined : change();
  const confirm = form.handleSubmit(() => {
    if (!action || submit.isPending) return;
    submit.mutate(action, { onSuccess: close, onError: (error) => {
      if (error instanceof ApiError && error.status === 403) toast.error(translateErrorMessage(problem(error)));
    } });
  });
  return <Dialog open onOpenChange={(open) => { if (!open && !submit.isPending) close(); }}>
    <DialogContent scrollMode="body">
      <DialogHeader>
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription className="[overflow-wrap:anywhere]">{archive
          ? t("{{name}} will stop taking new work. Current runs continue. Queued work waits for a decision.", { name: original?.name })
          : t("The lead is included automatically. Agents can work in several departments.")}</DialogDescription>
      </DialogHeader>
      <form onSubmit={(event) => void confirm(event)}>
        {!archive && <DialogBody className="space-y-4 pb-4">
          <Label className="block space-y-2"><span>{t("Department name")}</span>
            <Input required maxLength={100} {...form.register("name")} />
          </Label>
          <Label className="block space-y-2"><span>{t("Description (optional)")}</span>
            <Textarea rows={2} maxLength={2000} className="min-h-16" {...form.register("description")} />
          </Label>
          <div className="space-y-1">
            <Label className="block space-y-2"><span>{t("Instructions")}</span>
              <Textarea rows={4} aria-describedby={instructionsHint} aria-invalid={tooLong}
                aria-errormessage={tooLong ? instructionsHint + "-error" : undefined} {...form.register("instructions")} />
            </Label>
            <p className={secondary} id={instructionsHint}>{t("What every agent of this department gets with its work")}</p>
            {tooLong && <p role="alert" id={instructionsHint + "-error"} className="type-secondary text-destructive">{t("Use at most 20,000 characters.")}</p>}
          </div>
          {legacy && <div className="space-y-2 rounded-lg bg-overlay p-3">
            {original.leader?.type === "member" && <p className={secondary}>{t("Lead · A person")}</p>}
            <Label className="flex items-start gap-2">
              <Checkbox checked={replacePeople} onCheckedChange={(checked) => form.setValue("replacePeople", checked === true)} />
              <span>{t("Replace people in this department with the selected agents. Workspace access stays the same.")}</span>
            </Label>
          </div>}
          <Label className="block space-y-2"><span>{t("Department lead")}</span>
            <NativeSelect required={!!changingTeam} {...form.register("leader")}>
              <option value="">{t("Choose an agent")}</option>
              {roster.map((id) => <option key={id} disabled={archived.has(id)} value={id}>{label(id)}</option>)}
            </NativeSelect>
          </Label>
          <CreationNotice choice={appoint} />
          <Label className="block space-y-2"><span>{t("Who chooses the worker?")}</span>
            <NativeSelect {...form.register("routing")}>
              <option value="leader">{routingLabel("leader")}</option><option value="open">{routingLabel("open")}</option>
            </NativeSelect>
          </Label>
          <fieldset>
            <Label asChild><legend className="mb-1">{t("Agents")}</legend></Label>
            {roster.map((id) => <Label key={id} className="flex min-h-control cursor-pointer items-center gap-2 py-1">
              <Checkbox checked={leader === id || selected.includes(id)} disabled={leader === id || (archived.has(id) && !selected.includes(id))}
                onCheckedChange={(checked) => form.setValue("members", checked ? [...selected, id] : selected.filter((value) => value !== id))} />
              <span className="min-w-0 [overflow-wrap:anywhere]">
                {owners?.has(id) && !archived.has(id) && counts.get(names.get(id)!) === 1 ? <>
                  <bdi>{agents.rows.find(a => a.id === id)?.name}</bdi>
                  <bdi className="block text-muted-foreground">{owners.get(id)}</bdi>
                </> : label(id)}
              </span>
            </Label>)}
            {!roster.length && !agents.isPending && !agents.isError &&
              <p className={secondary}>{t("No eligible agents on this page.")}</p>}
            <DirectoryStatus query={agents} kind="agents" />
          </fieldset>
        </DialogBody>}
        {missing && <p role="alert" className={secondary}>{t("A selected agent is no longer available. Review the agents in this department.")}</p>}
        {tooMany && <p role="alert" className={secondary}>{t("Choose up to 200 agents in addition to the lead.")}</p>}
        {stale ? <p role="alert" className={secondary}>{t("This department changed. Reopen it to review the latest version.")}</p>
          : departments.isError ? <DirectoryStatus query={departments} kind="departments" />
          : submit.isError && <p role="alert" className="type-secondary text-destructive">{problem(submit.error)}</p>}
        <DialogFooter className="pt-4">
          <Button type="button" variant="ghost" disabled={submit.isPending} onClick={close}>{t("Back")}</Button>
          <Button type="submit" variant={archive ? "destructive" : "primary"}
            disabled={!action || submit.isPending}>
            {original && !archive ? t("Save") : title}
          </Button>
        </DialogFooter>
      </form>
    </DialogContent>
  </Dialog>;
}
