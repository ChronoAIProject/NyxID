import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { api, apiClient } from "@/lib/api-client";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useAppForm } from "@/components/ui/form";
import { Label } from "@/components/ui/label";
import { FEATURE_FLAG, userHasFeature } from "@/lib/feature-flags";
import { useAuthStore } from "@/stores/auth-store";

const routeNames = ["chat", "thinking", "channel", "specialist"] as const;
const routes = z.object({
  chat: z.string().nullish(), thinking: z.string().nullish(),
  channel: z.string().nullish(), specialist: z.string().nullish(),
  specialist_roles: z.record(z.string(), z.string()),
});
const policy = z.object({
  revision: z.string().nullable(), allowed_models: z.array(z.string()).nullable(),
  routes, unconfirmed_entitlements: z.array(z.string()),
});
type Policy = z.infer<typeof policy>;
type Edit = { inherit: boolean; allowed: string; specialties: string } & Record<typeof routeNames[number], string>;
type Props = { path: string; override?: boolean; orgEnabled?: boolean };

export function ModelPolicyEditor(props: Props) {
  const enabled = useAuthStore((state) => userHasFeature(state.user, FEATURE_FLAG.ASSISTANT_MODEL_POLICY));
  return (props.orgEnabled ?? enabled) ? <PolicyPanel {...props} /> : null;
}

function PolicyPanel(props: Props) {
  useUiTranslation();
  const actor = useAuthStore((state) => state.user?.id);
  const queryKey = ["assistant-model-policy", actor, props.path] as const;
  const current = useQuery({ queryKey, queryFn: async () => policy.parse(await api.get(props.path)) });
  if (current.error) return <p role="alert">{current.error.message}</p>;
  if (!current.data) return <p role="status">{translateUi("Loading model policy…")}</p>;
  return <PolicyForm key={props.path} {...props} initial={current.data} queryKey={queryKey} />;
}

function initialFields(data: Policy): Edit {
  return {
    inherit: data.allowed_models === null, allowed: data.allowed_models?.join("\n") ?? "",
    chat: data.routes.chat ?? "", thinking: data.routes.thinking ?? "",
    specialist: data.routes.specialist ?? "", channel: data.routes.channel ?? "",
    specialties: Object.entries(data.routes.specialist_roles).map(([role, model]) => `${role}=${model}`).join("\n"),
  };
}

function PolicyForm({ path, override, initial, queryKey }: Props & { initial: Policy; queryKey: readonly unknown[] }) {
  const cache = useQueryClient();
  const form = useAppForm<Edit>({ defaultValues: initialFields(initial) });
  const [revision, setRevision] = useState(initial.revision);
  const [warnings, setWarnings] = useState<string[]>([]);
  const save = useMutation({
    mutationFn: async (values: Edit | null) => {
      if (values === null) return policy.parse(await apiClient(path, { method: "DELETE", body: { expected_revision: revision } }));
      const specialties: Record<string, string> = Object.create(null);
      for (const line of values.specialties.split("\n").map((v) => v.trim()).filter(Boolean)) {
        const pair = line.split("=").map((part) => part.trim());
        if (pair.length !== 2 || !pair[0] || !pair[1] || Object.hasOwn(specialties, pair[0])) {
          throw new Error(translateUi("Enter one unique specialty=model pair per line."));
        }
        specialties[pair[0]] = pair[1];
      }
      return policy.parse(await api.put(path, {
        expected_revision: revision,
        allowed_models: values.inherit ? null : values.allowed.split("\n").map((v) => v.trim()).filter(Boolean),
        routes: { ...Object.fromEntries(routeNames.map((name) => [name, values[name].trim() || null])), specialist_roles: specialties },
      }));
    },
    onSuccess(data) {
      cache.setQueryData(queryKey, data);
      setRevision(data.revision);
      setWarnings(data.unconfirmed_entitlements);
      form.reset(initialFields(data));
    },
  });
  const labels = { chat: translateUi("Chat"), thinking: translateUi("Thinking"), channel: translateUi("Channel"), specialist: translateUi("Specialist") };
  return <form className="space-y-4 rounded-lg border border-border p-4" onSubmit={form.handleSubmit((values) => save.mutate(values))}>
    <h2 className="type-section-title">{translateUi("Model policy")}</h2>
    <Label className="flex items-center gap-2"><input type="checkbox" {...form.register("inherit")} />{translateUi("Inherit allowed models")}</Label>
    <Label className="block space-y-1">{translateUi("Allowed model IDs, one per line")}
      <textarea className="block w-full rounded-md border bg-background p-2" disabled={form.watch("inherit")} {...form.register("allowed")} />
    </Label>
    <fieldset className="grid gap-3 sm:grid-cols-2">
      <Label asChild><legend>{translateUi("Auto routes")}</legend></Label>
      {routeNames.map((name) => <Label key={name}>{labels[name]}<Input placeholder={translateUi("Inherit")} {...form.register(name)} /></Label>)}
    </fieldset>
    <Label className="block">{translateUi("Specialty routes, one specialty=model per line")}
      <textarea className="block w-full rounded-md border bg-background p-2" {...form.register("specialties")} />
    </Label>
    {save.error && <p role="alert">{save.error.message}</p>}
    {warnings.length > 0 && <p role="status">{translateUi("Entitlement unconfirmed for {{models}}", { models: warnings.join(", ") })}</p>}
    <div className="flex gap-2">
      <Button type="submit" disabled={save.isPending || !form.formState.isDirty}>{translateUi("Save changes")}</Button>
      {override && revision && <Button type="button" variant="outline" disabled={save.isPending} onClick={() => save.mutate(null)}>{translateUi("Remove override")}</Button>}
    </div>
  </form>;
}
