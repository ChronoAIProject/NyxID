import { useState } from "react";
import { useAppForm } from "@/components/ui/form";
import { FieldHelp, Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { WorkflowAction } from "@/hooks/use-workflows";
import { binding, type Candidate, type Inputs, type Need, type Version } from "@/schemas/workspace-contracts";
import { AssistantButton as Button } from "../ui/button";
import { nameOf, words } from "./words";

type Props = {
  version: Version;
  submit: (action: WorkflowAction) => Promise<void>;
  cancel: () => void;
  error?: string;
};

function Footer({ cancel, busy, label, error }: Pick<Props, "cancel" | "error"> & { busy: boolean; label: string }) {
  return <>
    {error && <p role="alert" className="type-body text-stop">{error}</p>}
    <div className="flex flex-wrap justify-end gap-2">
      <Button variant="quiet" disabled={busy} onClick={cancel}>{t("Back")}</Button>
      <Button type="submit" isLoading={busy}>{label}</Button>
    </div>
  </>;
}

function inputValue(need: Need, value: string) {
  if (!value.trim()) return undefined;
  switch (need.type) {
    case "choice": return need.choices?.includes(value) ? value : undefined;
    case "yes_no": return value === "yes" ? true : value === "no" ? false : undefined;
    case "number": return Number.isFinite(Number(value)) ? Number(value) : undefined;
    case "commit": return /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(value) ? value : undefined;
    case "url": {
      if (!/^https:\/\/[^/\s\\?#]+/i.test(value) || value.length > 2048 || /[\s\\]/.test(value) ||
          value.split(/[/?#]/)[2]?.includes("@") || !URL.canParse(value)) return undefined;
      return value;
    }
    case "text": return value;
  }
}

export function StartForm({ version: v, submit, ...rest }: Props) {
  const needs = v.outline.needs;
  const form = useAppForm({ defaultValues: { title: "", inputs: needs.map(() => "") } });
  const [invalid, setInvalid] = useState<number[]>([]);
  const start = form.handleSubmit(async ({ title, inputs }) => {
    const errors: number[] = [];
    const entries: [string, Inputs[string]][] = [];
    needs.forEach((need, i) => {
      const value = inputs[i] ?? "";
      const parsed = inputValue(need, value);
      if (parsed !== undefined) entries.push([need.name, parsed]);
      else if (need.required || value.trim()) errors.push(i);
    });
    setInvalid(errors);
    if (errors.length) return;
    await submit({ kind: "start", id: v.contract_id!, number: v.number, needs: Object.fromEntries(entries), title: title.trim() || undefined });
  });
  return <form className="space-y-4" onSubmit={event => void start(event)} noValidate>
    <Label className="block space-y-2"><span>{t("Run title (optional)")}</span><Input maxLength={200} {...form.register("title")} /></Label>
    {needs.map((need, i) => {
      const input = { ...form.register(`inputs.${i}`), required: need.required, "aria-invalid": invalid.includes(i) };
      return <Label key={need.name} className="block space-y-2">
        <span>{words(need.about || need.name)}{!need.required && <> · {t("Optional")}</>}</span>
        {need.type === "choice" || need.type === "yes_no" ? <NativeSelect {...input}>
          <option value="">{t("Choose an option")}</option>
          {need.type === "choice" ? need.choices?.map(c => <option key={c} value={c}>{words(c)}</option>) :
            <><option value="yes">{t("Yes")}</option><option value="no">{t("No")}</option></>}
        </NativeSelect> : need.type === "text" ? <Textarea {...input} /> :
          <Input {...input} type={need.type === "number" ? "number" : "text"} step="any" />}
        {invalid.includes(i) && <FieldHelp role="alert" className="block text-stop">
          {need.type === "commit" ? t("Enter 40 or 64 lowercase hexadecimal characters.") :
            need.type === "url" ? t("Use an HTTPS address without spaces or sign-in details.") : t("Enter a valid value.")}
        </FieldHelp>}
      </Label>;
    })}
    <Footer {...rest} label={t("Start workflow")} busy={form.formState.isSubmitting} />
  </form>;
}

export function ApproveForm({ version: v, people, submit, ...rest }: Props & { people: Candidate[] }) {
  const { roles, commands } = v.outline;
  const approval = v.approval?.hash === v.hash ? v.approval : undefined;
  const form = useAppForm({ defaultValues: {
    roles: roles.map(r => approval?.roles[r.name]?.id ?? ""),
    checks: commands.map(c => approval?.checks[c] ?? ""),
  } });
  const [invalid, setInvalid] = useState<number[]>([]);
  const available = people.filter(p => p.eligible);
  const fields = [
    ...roles.map((role, i) => ({
      name: ("roles." + i) as `roles.${number}`, title: words(role.name), help: words(role.about),
      options: available.filter(p => role.person ? p.type === "member" : !p.supports?.includes("commands")),
    })),
    ...commands.map((cmd, i) => ({
      name: ("checks." + i) as `checks.${number}`, title: cmd, help: t("Agent that runs this check"),
      options: available.filter(p => p.type === "agent" && p.supports?.includes("commands") && p.capabilities?.includes("command:" + cmd)),
    })),
  ];
  const approve = form.handleSubmit(async values => {
    const errors: number[] = [];
    const picked = fields.map((f, i) => f.options.find(p => p.id === [...values.roles, ...values.checks][i]));
    picked.forEach((p, i) => {
      const role = roles[i];
      if (!p || role?.never?.some(other => {
        const q = picked[roles.findIndex(r => r.name === other)];
        return q && (p.id === q.id || (role.apart === "owners" && (p.ownerId ?? p.id) === (q.ownerId ?? q.id)));
      })) errors.push(i);
    });
    setInvalid(errors);
    if (errors.length) return;
    const result = binding.parse({ hash: v.hash,
      roles: Object.fromEntries(roles.map((r, i) => [r.name, { id: picked[i]!.id, type: picked[i]!.type }])),
      checks: Object.fromEntries(commands.map((c, i) => [c, values.checks[i]])),
    });
    await submit({ kind: "approve", id: v.contract_id!, number: v.number, binding: result });
  });
  return <form className="space-y-4" onSubmit={event => void approve(event)} noValidate>
    {fields.map(({ name, title, help, options }, i) => {
      const selected = form.watch(name);
      const person = options.find(p => p.id === selected);
      return <Label key={name} className="block space-y-1.5">
        <span className="block text-foreground">{title}</span>
        <FieldHelp className="block">{help}</FieldHelp>
        <NativeSelect required {...form.register(name)} aria-invalid={invalid.includes(i)}>
          <option value="">{t("Choose an option")}</option>
          {options.map(p => <option key={p.id} value={p.id}>{nameOf(people, p)}</option>)}
        </NativeSelect>
        {person?.owner && <FieldHelp className="block text-faint">{t("Owned by {{name}}", { name: person.owner })}</FieldHelp>}
        {!options.length ? <span role="alert">{t("Nobody available for this assignment.")}</span> :
          invalid.includes(i) && <FieldHelp role="alert" className="block text-stop">
            {person ? t("Choose someone independent of the other role.") : t("Choose an option")}
          </FieldHelp>}
      </Label>;
    })}
    <Footer {...rest} label={t("Approve version")} busy={form.formState.isSubmitting} />
  </form>;
}
