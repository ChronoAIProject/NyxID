import { useId, useState } from "react";
import { useAppForm } from "@/components/ui/form";
import { FieldHelp, Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { DialogFooter } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { workflowMessage, type Section, type WorkflowAction } from "@/hooks/use-workflows";
import { binding, provenPromises, knownInput, safeWorkflowUrl, type Candidate, type Inputs, type Need, type Version } from "@/schemas/workspace-contracts";
import { AssistantButton as Button } from "../ui/button";
import { SectionState } from "./section";
import { candidateName, isolate, labels, nameOf } from "./words";

type ApprovalDraft = { roles: { id: string; role?: string }[]; checks: string[] };

export type Draft = {
  start?: { title: string; inputs: string[] };
  approve?: ApprovalDraft;
};

type Props = {
  template?: boolean;
  busy?: boolean;
  draft?: Draft;
  roleConflict?: boolean;
  version: Version;
  submit: (action: WorkflowAction) => Promise<void>;
  cancel: () => void;
  error?: string;
  field?: string;
  onEdit?: (changes: Draft) => void;
};

function Footer({ cancel, busy, label, error, disabled }: Pick<Props, "cancel" | "error"> & { busy: boolean; label: string; disabled?: boolean }) {
  return <>
    {error && <p role="alert" className="type-body text-stop">{error}</p>}
    <DialogFooter className="bg-panel">
      <Button variant="quiet" disabled={busy} onClick={cancel}>{t("Back")}</Button>
      <Button type="submit" isLoading={busy} disabled={busy || disabled}>{label}</Button>
    </DialogFooter>
  </>;
}

function inputValue(need: Need, raw: string) {
  const value = need.type === "url" || need.type === "commit" ? raw.trim() : raw;
  if (!value.trim()) return undefined;
  switch (need.type) {
    case "choice": return need.choices?.includes(value) ? value : undefined;
    case "yes_no": return value === "yes" ? true : value === "no" ? false : undefined;
    case "number": {
      const number = Number(value);
      return /^-?\d+$/.test(value.trim()) && Number.isSafeInteger(number) ? number : undefined;
    }
    case "commit": return /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(value) ? value : undefined;
    case "url": return safeWorkflowUrl(value) ? value : undefined;
    default: return value;
  }
}

export function StartForm({ version: v, template, submit, field, draft, onEdit, ...rest }: Props) {
  const label = labels(template);
  const needs = v.outline.needs;
  const form = useAppForm({ defaultValues: draft?.start ?? { title: "", inputs: needs.map(() => "") } });
  const group = useId();
  const [attempted, setAttempted] = useState(false);
  const start = form.handleSubmit(async ({ title, inputs }) => {
    const errors: number[] = [];
    const entries: [string, Inputs[string]][] = [];
    needs.forEach((need, i) => {
      const value = inputs[i] ?? "";
      const parsed = inputValue(need, value);
      if (parsed !== undefined) entries.push([need.name, parsed]);
      else if (need.required || value.trim()) errors.push(i);
    });
    setAttempted(true);
    if (errors.length) return;
    await submit({ kind: "start", id: v.contract_id!, number: v.number, needs: Object.fromEntries(entries), title: title.trim() || undefined });
  });
  return <form onChange={() => onEdit?.({ start: form.getValues() })} className="space-y-4" onSubmit={event => void start(event)} noValidate>
    <Label className="block space-y-2"><span>{t("Run title (optional)")}</span><Input maxLength={200} {...form.register("title")} /></Label>
    {needs.map((need, i) => {
      const about = label(need.about || need.name);
      const split = need.type === "yes_no" ? about.search(/[?？]/) + 1 : 0;
      const help = split ? about.slice(split).trim() : "";
      const refused = field === "/needs/" + need.name;
      const id = group + i;
      const value = form.watch(`inputs.${i}`) ?? "";
      const invalid = refused || (attempted && (need.required || !!value.trim()) && inputValue(need, value) === undefined);
      const input = { ...form.register(`inputs.${i}`), id, required: need.required, "aria-invalid": invalid,
        "aria-describedby": [help && id + "-help", invalid && id + "-error"].filter(Boolean).join(" ") || undefined };
      return <div key={need.name} className="space-y-2">
        <Label htmlFor={id}><bdi>{split ? about.slice(0, split) : about}</bdi>{!need.required && <> · {t("Optional")}</>}</Label>
        {help && <FieldHelp className="block" id={id + "-help"}>{help}</FieldHelp>}
        {need.type === "choice" || need.type === "yes_no" ? <NativeSelect {...input}>
          <option value="">{t("Choose an option")}</option>
          {need.type === "choice" ? need.choices?.map(c => <option key={c} value={c}>{label(c)}</option>) :
            <><option value="yes">{t("Yes")}</option><option value="no">{t("No")}</option></>}
        </NativeSelect> : need.type === "text" || !knownInput(need.type) ? <Textarea {...input} /> :
          <Input {...input} type="text" inputMode={need.type === "number" ? "decimal" : undefined} />}
        {invalid && <FieldHelp id={id + "-error"} role="alert" className="block text-stop">
          {need.type === "commit" ? t("Paste the full 40-character or 64-character commit hash using digits 0 to 9 and lowercase letters a to f.") :
            need.type === "url" ? t("Use an HTTPS address without spaces or sign-in details.") : t("Enter a valid value.")}
        </FieldHelp>}
      </div>;
    })}
    <Footer {...rest} label={t("Start workflow")} busy={rest.busy || form.formState.isSubmitting} />
  </form>;
}

function Choices({ options, role }: { options: Candidate[]; role: boolean }) {
  const groups = new Map<string, { name: string; agents: Candidate[] }>();
  const others: Candidate[] = [];
  const checks: Candidate[] = [];
  for (const p of options) {
    if (p.type !== "agent") continue;
    if (role && p.supports?.includes("commands")) {
      checks.push(p);
      continue;
    }
    const department = p.departments?.[0];
    if (!department) others.push(p);
    else {
      const group = groups.get(department.id) ?? { name: department.name, agents: [] };
      group.agents.push(p);
      groups.set(department.id, group);
    }
  }
  const group = (id: string, label: string, rows: Candidate[]) => rows.length > 0 &&
    <optgroup key={id} label={label}>{rows.map(p => <option key={p.id} value={p.id}>{candidateName(p)}</option>)}</optgroup>;
  return <>
    {group("people", t("People"), options.filter(p => p.type === "member"))}
    {Array.from(groups, ([id, g]) => group(id, g.name, g.agents))}
    {group("agents", t("Agents without a department"), others)}
    {group("departments", t("Departments"), options.filter(p => p.type === "department"))}
    {group("checks", t("Agents that run checks"), checks)}
  </>;
}

function About({ person, people }: { person: Candidate; people: Candidate[] }) {
  if (person.type === "member") return person.role;
  if (person.type === "department") {
    const { leader, members } = person;
    return <>
      <span className="block">{!leader ? t("No leader") : leader.type === "unknown" ? t("Lead · Someone else") :
        t("Lead · {{name}}", { name: nameOf(people, leader) })}</span>
      <span className="block">{t("Members")} · {members?.map(m => isolate(nameOf(people, m))).join(", ") || t("None")}</span>
    </>;
  }
  return <>
    <span className="block">{person.departments?.length
      ? t("Department · {{name}}", { name: person.departments.map(d => isolate(d.name)).join(", ") }) : t("No department")}</span>
    {person.description && <bdi className="line-clamp-2">{person.description}</bdi>}
    {person.owner && <span className="block text-faint">{t("Owned by {{name}}", { name: isolate(person.owner) })}</span>}
  </>;
}

export function ApproveForm({ version: v, template, people, roster, prepared, submit, field, draft, roleConflict, onEdit, ...rest }: Props & {
  people: Candidate[]; roster?: Section; prepared?: Map<string, string>;
}) {
  const label = labels(template);
  const { roles, commands } = v.outline;
  const proven = provenPromises(v);
  const unproven = v.promises.filter(p => !proven.includes(p));
  const approval = v.approval?.hash === v.hash ? v.approval : undefined;
  const form = useAppForm<ApprovalDraft>({ defaultValues: draft?.approve ?? (prepared ? {
    roles: roles.map(r => ({ id: prepared.get(r.name) ?? "" })),
    checks: commands.map(c => prepared.get("check-" + c) ?? ""),
  } : {
    roles: roles.map(r => approval?.roles[r.name] ?? { id: "" }),
    checks: commands.map(c => approval?.checks[c] ?? ""),
  }) });
  const group = useId();
  const [attempted, setAttempted] = useState(!!prepared);
  const available = people.filter(p => p.eligible);
  const judging = new Set(v.outline.reviewed ? v.outline.states
    .filter(state => (state.phase ?? state.name) === "Judging").flatMap(state => state.steps) : []);
  const work = new Set(v.outline.steps.filter(s => s.kind === "work").map(s => s.role));
  const fields = [
    ...roles.map((role, i) => {
      const steps = v.outline.steps.filter(s => s.role === role.name);
      const person = role.person || steps.some(s => s.kind === "decide");
      const judge = steps.some(s => s.kind === "review" && judging.has(s.number));
      const values = steps.some(s => s.kind === "review" || (s.kind === "work" && s.gives?.some(g => g.required)));
      return {
        name: ("roles." + i) as `roles.${number}`, title: label(role.name), help: label(role.about), judge,
        independentOfWork: steps.some(s => s.kind === "review"),
        options: available.filter(p => {
          if (person) return p.type === "member";
          if (p.type !== "agent") return !judge;
          return !values || p.supports?.includes("expected_values");
        }),
        missing: person ? t("No active workspace member is available for this role.")
          : judge ? t("Choose a connected agent who can return the required values and runs no checks.")
          : values ? t("Choose a member, a department or a connected agent who can return the required values.")
          : t("Nobody available for this assignment."),
      };
    }),
    ...commands.map((cmd, i) => {
      const report = v.outline.steps.some(step => step.kind === "check" && step.run === cmd && step.report);
      return {
        name: ("checks." + i) as `checks.${number}`, title: t("Automated check ({{command}})", { command: cmd }),
        judge: false, independentOfWork: true,
        help: t("Choose an agent allowed to run {{command}}.", { command: cmd }),
        options: available.filter(p => p.type === "agent" && p.supports?.includes("commands") &&
          p.supports.includes("expected_values") && (!report || p.supports.includes("check_reports")) &&
          p.capabilities?.includes("command:" + cmd)),
        missing: report ? t("No connected agent can run {{command}} and return values and a report.", { command: cmd })
          : t("No connected agent can run {{command}} and return values.", { command: cmd }),
      };
    }),
  ];
  const assignments = (values: ApprovalDraft) => {
    const ids = [...values.roles.map(r => r.id), ...values.checks];
    const picked = fields.map((f, i) => f.options.find(p => p.id === ids[i]));
    const errors = picked.map((person, i) => {
      const role = roles[i];
      if (roster) return;
      if (!fields[i]!.options.length) return fields[i]!.missing;
      if (!person) return t("Choose an option");
      // Guild checks the individual workers when they claim department orders.
      if (person.type === "department") return;
      if (fields[i]!.judge && picked.slice(roles.length).some(p => p?.id === person.id)) {
        return t("The judge cannot run any of the checks.");
      }
      const conflicts = role?.never?.filter(other => {
        const q = picked[roles.findIndex(r => r.name === other)];
        return q && q.type !== "department" && (person.id === q.id ||
          (role.apart === "owners" && (person.ownerId ?? person.id) === (q.ownerId ?? q.id)));
      });
      if (!conflicts?.length && fields[i]!.independentOfWork) {
        const own = roles.find((r, j) => work.has(r.name) && picked[j]?.id === person.id);
        if (own) return t("Cannot be the same person or agent as {{roles}}.", { roles: isolate(label(own.name)) });
      }
      if (!conflicts?.length) return;
      const names = conflicts.map(r => isolate(label(r))).join(", ");
      return role?.apart === "owners"
        ? t("Choose a different person, or an agent with a different owner, than {{roles}}.", { roles: names })
        : t("Cannot be the same person or agent as {{roles}}.", { roles: names });
    });
    return { picked, errors };
  };
  const choices = form.watch();
  const current = assignments(choices);
  const placeholder = roster ? roster.loading ? t("Loading…") : workflowMessage(roster.error) : t("Choose an option");
  const approve = form.handleSubmit(async values => {
    if (roster) return;
    setAttempted(true);
    const { picked, errors } = assignments(values);
    if (errors.some(Boolean)) return;
    const result = binding.parse({ hash: v.hash,
      roles: Object.fromEntries(roles.map((r, i) => [r.name, { ...values.roles[i], type: picked[i]!.type }])),
      checks: Object.fromEntries(commands.map((c, i) => [c, values.checks[i]])),
    });
    await submit({ kind: "approve", id: v.contract_id!, number: v.number, binding: result });
  });
  return <form onChange={() => onEdit?.({ approve: form.getValues() })} className="space-y-4" onSubmit={event => void approve(event)} noValidate>
    {prepared && <p className="type-body-strong">{t("Someone prepared these choices for you, so check them before you approve.")}</p>}
    <p className="type-body">{t("Choose who handles each role when a member starts this version. Approving lets members start new runs, and nothing runs yet.")}</p>
    <SectionState section={roster} label={t("Roles")} />
    {fields.map(({ name, title, help, options }, i) => {
      const refused = field === (i < roles.length ? "/roles/" + roles[i]!.name : "/checks/" + commands[i - roles.length]);
      const person = current.picked[i];
      const id = group + i;
      const error = refused ? (roleConflict ? t("Choose someone independent of the other role.") : t("Enter a valid value."))
        : (attempted || !options.length) && current.errors[i];
      return <div key={name} className="space-y-1.5">
        <Label htmlFor={id} className="block text-foreground"><bdi>{title}</bdi></Label>
        <FieldHelp id={id + "-help"} className="block"><bdi>{help}</bdi>
          {roster && !options.length && <span className="sr-only"> {placeholder}</span>}
        </FieldHelp>
        <NativeSelect id={id} required disabled={rest.busy || !!roster || !options.length} name={name} value={person?.id ?? ""} aria-invalid={!!error}
          onChange={e => form.setValue(name, i < roles.length ? { id: e.target.value } : e.target.value)}
          aria-describedby={[id + "-help", person && id + "-about", error && id + "-error"].filter(Boolean).join(" ")}>
          <option value="">{placeholder}</option>
          <Choices options={options} role={i < roles.length} />
        </NativeSelect>
        {person && <FieldHelp id={id + "-about"} className="block">
          {person.type === "department" && choices.roles[i]?.role !== undefined &&
            <span className="block">{nameOf(people, { ...choices.roles[i], type: person.type })}</span>}
          <About person={person} people={people} />
          {i < roles.length && person.supports?.includes("commands") && <span className="block text-ask">
            {t("This agent can take this role only if it also works with a model.")}
          </span>}
        </FieldHelp>}
        {error && <FieldHelp id={id + "-error"} role="alert" className="block text-stop">{error}</FieldHelp>}
      </div>;
    })}
    {!!unproven.length && <div className="space-y-1">
      <p className="type-body-strong">{t("Promises not proven · {{total}}", { total: unproven.length })}</p>
      <ul className="list-disc pl-5">{unproven.map(p => <li key={p.id}><bdi>{p.text}</bdi></li>)}</ul>
    </div>}
    <Footer {...rest} label={t("Approve version")} disabled={!!roster || fields.some(f => !f.options.length)} busy={rest.busy || form.formState.isSubmitting} />
  </form>;
}
