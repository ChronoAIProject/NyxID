import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { KeyRound, Plus, Settings2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Label } from "@/components/ui/label";
import { Input } from "@/components/ui/input";
import { useCreateAssistantConnectLink } from "@/hooks/use-connect-links";
import { useCreateKey } from "@/hooks/use-keys";
import { nyxBotQueryKeys, useCustomModelProvider } from "@/hooks/use-nyxbot-agents";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { api } from "@/lib/api-client";
import type { OwnDeclaration, OwnProvider } from "@/schemas/platform-models";
import { useAuthStore } from "@/stores/auth-store";
import { AssistantLinkModal } from "./assistant-link-modals";
import { ManageConnectionModal } from "./manage-connection-modal";

type Connection = OwnProvider["connections"][number];
type Editor = { provider: OwnProvider; connection?: Connection };

function useRefreshModels() {
  const userId = useAuthStore(state => state.user?.id);
  const client = useQueryClient();
  return () => void client.invalidateQueries({queryKey: nyxBotQueryKeys.models(userId)});
}

export function CustomEndpointEditor({ onSaved }: { readonly onSaved: () => void }) {
  useUiTranslation();
  const { data: provider, isLoading, isError } = useCustomModelProvider();
  const refresh = useRefreshModels();
  if (isLoading) return <p role="status">{translateUi("Loading…")}</p>;
  if (isError) return <p role="alert">{translateUi("Could not open setup. Try again.")}</p>;
  if (!provider) return <p role="alert">{translateUi("Custom model endpoints are unavailable for this account.")}</p>;
  return <ModelForm editor={{ provider }} done={() => { refresh(); onSaved(); }} />;
}

function ModelForm({ editor, done }: { readonly editor: Editor; readonly done: () => void }) {
  const { provider, connection } = editor;
  const previous = connection?.declaration;
  const create = useCreateKey();
  const [saved, setSaved] = useState(connection?.id);
  const [failed, setFailed] = useState(false);
  const form = useAppForm({
    defaultValues: {
      url: "", key: "", noKey: false, protocol: previous?.protocol ?? provider.protocol ?? "openai_completions",
      models: previous?.models.join(", ") ?? "", context: previous?.context ?? 16384,
      output: previous?.output ?? 2048, tools: previous?.tools ?? false, images: previous?.images ?? false,
    },
  });
  const submit = form.handleSubmit(async values => {
    setFailed(false);
    const models = [...new Set(values.models.split(/[\s,]+/).filter(Boolean))];
    if (!models.length || models.length > 32 || models.some(m => !/^[a-zA-Z0-9._:/@+-]{1,128}$/.test(m))
      || values.output >= values.context) {
      setFailed(true);
      return;
    }
    try {
      let id = saved;
      if (!id) {
        const url = new URL(values.url);
        if (url.protocol !== "https:" || url.username || url.password || url.search || url.hash) throw new Error();
        const anthropic = values.protocol === "anthropic_messages";
        const row = await create.mutateAsync({
          endpoint_url: url.href, label: url.hostname,
          credential: values.noKey ? undefined : values.key.trim(),
          auth_method: values.noKey ? "none" : anthropic ? "header" : "bearer",
          auth_key_name: anthropic ? "x-api-key" : "Authorization",
        });
        id = row.id;
        setSaved(id);
        form.resetField("key");
        create.reset();
      }
      await api.put<void>(`/assistant/nyxagent/own-models/${id}`, {
        models, protocol: values.protocol, tools: values.tools, images: values.images,
        context: values.context, output: values.output,
      } satisfies OwnDeclaration);
      done();
    } catch {
      setFailed(true);
    }
  });
  const noKey = form.watch("noKey");
  return (
    <form className="grid gap-3 type-body" onSubmit={e => { e.stopPropagation(); void submit(e); }}>
      {!saved && <Label>{translateUi("Base URL")}<Input autoFocus type="url" required placeholder="https://example.com/v1" {...form.register("url")} /></Label>}
      {!provider.protocol && <Label>{translateUi("Model protocol")}
        <select className="block w-full rounded-lg border border-line bg-box p-2" {...form.register("protocol")}>
          <option value="openai_completions">{translateUi("OpenAI Chat Completions")}</option>
          <option value="openai_responses">{translateUi("OpenAI Responses")}</option>
          <option value="anthropic_messages">{translateUi("Anthropic Messages")}</option>
        </select>
      </Label>}
      {!saved && <>
        <Label><input type="checkbox" {...form.register("noKey")} /> {translateUi("No key required")}</Label>
        {!noKey && <Label>{translateUi("API key")}<Input type="password" autoComplete="new-password" required {...form.register("key")} /></Label>}
      </>}
      <Label>{translateUi("Model IDs, separated by commas")}<Input required {...form.register("models")} /></Label>
      <Label><input type="checkbox" {...form.register("tools")} /> {translateUi("Supports function calls (needed for NyxBot tools)")}</Label>
      <Label><input type="checkbox" {...form.register("images")} /> {translateUi("Supports image input")}</Label>
      <details>
        <summary>{translateUi("Token limits")}</summary>
        <Label>{translateUi("Context window")}<Input type="number" min={4096} max={128000} required {...form.register("context",{valueAsNumber:true})} /></Label>
        <Label>{translateUi("Maximum output tokens")}<Input type="number" min={16} max={8192} required {...form.register("output",{valueAsNumber:true})} /></Label>
      </details>
      {failed && <p role="alert">{translateUi("Check the endpoint, model IDs and limits, then try again.")}</p>}
      <Button type="submit" disabled={form.formState.isSubmitting}>{translateUi("Save models")}</Button>
    </form>
  );
}

export function OwnModels({providers, open, onClose, onPick}: {
  readonly providers: readonly OwnProvider[];
  readonly open: boolean;
  readonly onClose: () => void;
  readonly onPick?: (id: string) => void;
}) {
  useUiTranslation();
  const refresh = useRefreshModels();
  const connect = useCreateAssistantConnectLink();
  const [href,setHref] = useState<string | null>(null);
  const [editor,setEditor] = useState<Editor>();
  const [manage,setManage] = useState<Connection>();
  const close = () => { setEditor(undefined); setManage(undefined); setHref(null); onClose(); };
  return (
    <Dialog open={open} onOpenChange={v => { if (!v) close(); }}>
      <DialogContent scrollMode="body" className="bg-panel">
        <DialogHeader>
          <DialogTitle>{translateUi("Use your own key")}</DialogTitle>
          <DialogDescription>{translateUi("Your provider bills you directly. Connection fees may apply. Auto never uses these keys.")}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          {editor ? <>
            <Button type="button" variant="ghost" onClick={() => setEditor(undefined)}>{translateUi("Back")}</Button>
            <ModelForm editor={editor} done={() => { setEditor(undefined); refresh(); }} />
          </> : providers.map(provider => (
            <section key={provider.slug ?? "custom"} className="border-b border-line py-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <h3 className="type-card-title">{provider.slug ? provider.name : translateUi("Custom endpoint")}</h3>
                {provider.slug ? <Button type="button" variant="outline" disabled={connect.isPending}
                  onClick={() => { if (provider.slug) connect.mutate({serviceSlug:provider.slug,personal:true},{onSuccess:setHref}); }}>
                  <KeyRound aria-hidden />{translateUi("Connect your key")}
                </Button> : <Button type="button" variant="outline" onClick={() => setEditor({provider})}>
                  <Plus aria-hidden />{translateUi("Add endpoint")}
                </Button>}
              </div>
              {provider.connections.map(c => (
                <div key={c.id} className="mt-2 grid gap-1">
                  <span className="break-all type-secondary">{c.label}</span>
                  {!c.granted && <p>{translateUi("Give this specialist access to this connection in Grants.")}</p>}
                  {c.models.map(m => onPick ? <Button key={m.id} type="button" variant="ghost" className="justify-start"
                    onClick={() => {onPick(m.id); close();}}>{m.name} · {translateUi("Your key")}</Button> :
                    <span key={m.id} className="break-all">{m.name} · {translateUi("Your key")}</span>)}
                  <div className="flex flex-wrap gap-1">
                    <Button type="button" variant="ghost" onClick={() => setEditor({provider,connection:c})}><Settings2 aria-hidden />{translateUi("Edit models")}</Button>
                    <Button type="button" variant="ghost" onClick={() => setManage(c)}>{translateUi("Manage or remove")}</Button>
                  </div>
                </div>
              ))}
            </section>
          ))}
          {connect.isError && <p role="alert">{translateUi("Could not open setup. Try again.")}</p>}
        </DialogBody>
        <AssistantLinkModal href={href} onClose={() => {setHref(null);refresh();}} />
        {manage && <ManageConnectionModal presentation="panel" keyIds={[manage.id]} serviceName={manage.label}
          onClose={() => {setManage(undefined);refresh();}} />}
      </DialogContent>
    </Dialog>
  );
}
