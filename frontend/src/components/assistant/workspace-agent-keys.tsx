import { useState } from "react";
import { z } from "zod";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { useWorkspaceChange, useWorkspaceRead, type Board } from "@/hooks/use-assistant-workspaces";
import { ApiError } from "@/lib/api-error";
import { id } from "@/schemas/assistant_workspaces";
import { useCardTranslation } from "./card-language";

const key = z.object({ id: z.string().uuid(), name: z.string() });
const keys = z.object({
  agent: id("agt"), configured: z.boolean(), linked: key.array(),
  available: key.extend({ allowed: z.boolean() }).array(),
});
type Props = { board: Board; agent: string; name: string };

function KeyForm({ board, agent }: Omit<Props, "name">) {
  const { t } = useCardTranslation();
  const query = useWorkspaceRead({ ...board, view: "agent_keys", filters: { agent } }, keys);
  const change = useWorkspaceChange(board);
  const form = useAppForm({ defaultValues: { key: "" } });
  const selected = form.watch("key");
  const [removing, confirm] = useState<string>();
  const data = query.data;
  const busy = change.isPending || query.isFetching;
  const error = change.error instanceof ApiError ? change.error.errorResponse.error : undefined;
  const problem = () => {
    switch (error) {
      case "key_taken": return t("Another agent in this workspace already uses this key.");
      case "key_inactive": return t("This key is no longer active. Choose another key.");
      case "key_service_denied": return t("This key can’t use the workspace service. Choose another key.");
      case "key_service_unavailable": return t("Workspace sign-in with keys is unavailable. Ask an administrator to check the connection.");
      default: return t("Couldn’t confirm the change. Refresh the key list before trying again.");
    }
  };
  if (query.isError || (data && data.agent !== agent)) return <p role="alert">{t("Couldn’t load your keys.")}</p>;
  if (!data) return <p role="status">{t("Loading…")}</p>;
  const linked = data.linked.length > 0;
  const allowed = data.available.some(k => k.allowed && k.id === selected);
  return <div className="space-y-4">
    <p className="type-secondary">{t("A linked key lets a program sign in as this agent in this workspace.")}</p>
    {linked && <>
      <p className="type-secondary">{t("Link the new key first. Switch the program to it before removing the old key.")}</p>
      <ul className="space-y-2">
        {data.linked.map(k => <li key={k.id} className="flex flex-wrap items-center justify-between gap-2">
          <bdi className="type-secondary-emphasis [overflow-wrap:anywhere]">{k.name} · {k.id.slice(-8)}</bdi>
          {removing === k.id ? <div className="space-y-2">
            <p className="type-secondary">{t("Programs using this key will lose access to this agent.")}</p>
            <div className="flex flex-wrap gap-2">
              <Button size="sm" variant="outline" disabled={busy} onClick={() => confirm(undefined)}>{t("Cancel")}</Button>
              <Button size="sm" variant="destructive" disabled={busy} onClick={() => change.mutate({
                kind: "remove_agent_key", agent, key_id: k.id,
              }, { onSuccess: () => confirm(undefined) })}>{t("Confirm removal")}</Button>
            </div>
          </div> : <Button size="sm" variant="outline" disabled={busy} onClick={() => confirm(k.id)}>
            {t("Remove key")}<span className="sr-only"> · {k.name} · {k.id.slice(-8)}</span>
          </Button>}
        </li>)}
      </ul>
    </>}
    {data.configured ? <form className="space-y-3" onSubmit={form.handleSubmit(({ key }) => {
      if (!busy && allowed) change.mutate({ kind: "link_agent_key", agent, key_id: key },
        { onSuccess: () => { form.reset(); confirm(undefined); } });
    })}>
      <Label className="block">{linked ? t("Replace key") : t("Link a NyxID key")}
        <NativeSelect className="mt-1 w-full" disabled={busy} required {...form.register("key")}>
          <option value="">{t("Choose a key")}</option>
          {data.available.map(k => <option key={k.id} value={k.id} disabled={!k.allowed}>
            {k.name} · {k.id.slice(-8)}{!k.allowed && t(" · No workspace service access")}
          </option>)}
        </NativeSelect>
      </Label>
      {!data.available.length && <p className="type-secondary">{t("No other active personal agent keys.")}</p>}
      <Button size="sm" type="submit" disabled={busy || !allowed}>{t("Link key")}</Button>
    </form> : <p className="type-secondary">{t("Workspace sign-in with keys is unavailable. Ask an administrator to check the connection.")}</p>}
    {change.error && <p role="alert" className="type-secondary">{problem()}</p>}
    <Button size="sm" variant="outline" disabled={busy} onClick={() => void query.refetch()}>{t("Refresh")}</Button>
  </div>;
}

export function AgentKeys({ board, agent, name }: Props) {
  const { t } = useCardTranslation();
  const [open, show] = useState(false);
  return <div>
    <Button size="sm" variant="link" className="h-auto whitespace-normal px-0 text-left" onClick={() => show(true)}>
      {t("NyxID keys")}<span className="sr-only"> · <bdi>{name}</bdi></span>
    </Button>
    <Dialog open={open} onOpenChange={show}>
      <DialogContent aria-describedby={undefined} className="max-h-[90dvh] overflow-y-auto">
        <DialogHeader><DialogTitle>{t("NyxID keys")} · <bdi>{name}</bdi></DialogTitle></DialogHeader>
        {open && <KeyForm board={board} agent={agent} />}
      </DialogContent>
    </Dialog>
  </div>;
}
