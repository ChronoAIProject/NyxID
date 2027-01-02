import { useContext, useEffect, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { Copy, ExternalLink } from "lucide-react";
import { z } from "zod";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { useWorkspaceChange, useWorkspaceRead, type Board, type Session } from "@/hooks/use-assistant-workspaces";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { ApiError } from "@/lib/api-error";
import { scheduleDeadline } from "@/lib/schedule-deadline";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { id, workspaceId } from "@/schemas/assistant_workspaces";
import { useAuthStore } from "@/stores/auth-store";
import { useCardTranslation } from "./card-language";
import { DecisionCardInteractionBlocked } from "./decision-card-presentation";

const guide = "https://github.com/ChronoAIProject/chrono-guild/blob/main/docs/runner.md#get-the-runner";
const options = z.object({ read: z.string().min(1), edit: z.string().min(1) });
const target = z.object({ id: id("agt"), name: z.string() });
const registration = target.extend({
  plan: z.object({ program: z.enum(["claude", "codex"]).optional(), repository_access: z.enum(["read", "edit"]).optional() }).optional(),
  last_seen_at: z.iso.datetime({ offset: true }).nullish(), claude: options, codex: options,
});
const settings = z.union([z.object({ id: id("agt"), heca: z.literal(true) }), registration,
  z.object({ header: z.string().min(1), agents: z.array(registration).min(1).max(32) }),
]);
const preview = z.object({
  workspace: workspaceId, name: z.string(), conversation: z.string(),
  turn_id: z.string().optional(), owner_requested_settings: z.boolean().optional(),
  agents: target.extend({ never_connected: z.boolean().optional() }).array().optional(),
  heca: z.literal(true).optional(), add: z.string().optional(),
});

export function ComputerStatus({ seen }: { seen?: string | null }) {
  const { t, language } = useCardTranslation();
  const at = seen ? Date.parse(seen) : NaN;
  const [now, setNow] = useState(Date.now);
  // Age the label locally without polling the runner.
  useEffect(() => {
    if (Number.isFinite(at)) return scheduleDeadline(at + 60_000, setNow);
  }, [at]);
  if (!Number.isFinite(at)) return t("Not connected yet");
  const age = now - at;
  return age >= 0 && age < 60_000 ? t("Last seen a moment ago")
    : t("Last seen {{time}}", { time: new Date(at).toLocaleString(language) });
}

type Runner = { program: "claude" | "codex"; access: "read" | "edit" };
function defaults(row: z.infer<typeof registration>): Runner {
  return { program: row.plan?.program ?? "claude", access: "read" };
}
type Destination = { agent: string; proposal?: never } | { proposal: string; agent?: never };

function Settings({ board, agent, proposal }: { board: Board } & Destination) {
  const { t } = useCardTranslation();
  const [choices, setChoices] = useState<Record<string, Runner>>({});
  const [copied, setCopied] = useState<{ content: string; ok: boolean }>();
  const query = useWorkspaceRead({ ...board, view: "computer", filters: { agent, proposal } }, settings);
  const data = query.data;
  if (query.error || (data && ("id" in data ? data.id !== agent : !proposal))) return <p role="alert">{t("Couldn’t load this agent’s settings. Check your workspace access.")}</p>;
  if (!data) return <p role="status">{t("Loading…")}</p>;
  if ("heca" in data) return <p role="status">{t("Heca runs this agent. Keep Heca open on that computer.")}</p>;
  const agents = "agents" in data ? data.agents : [data];
  // The server serializes complete TOML tables. No names or descriptions
  // from the card are interpolated into the file here.
  const content = ("header" in data ? data.header : "") + agents.map(row => {
    const { program, access } = choices[row.id] ?? defaults(row);
    return row[program][access];
  }).join("\n");
  return <div className="min-w-0 space-y-3 type-secondary">
    {"id" in data && <div className="flex flex-wrap justify-between gap-2">
      <bdi className="type-body-strong [overflow-wrap:anywhere]">{data.name}</bdi>
      <span><ComputerStatus key={data.last_seen_at} seen={data.last_seen_at} /></span>
    </div>}
    <p>{t("Agents on this computer can also give work to this workspace.")}</p>
    <ol className="list-decimal space-y-4 pl-5 marker:text-muted-foreground">
      <li><a className="inline-flex items-center gap-1 type-action-link text-primary-text" href={guide} target="_blank" rel="noopener noreferrer">
        {t("Get the runner")} <ExternalLink className="size-3" /></a></li>
      <li className="space-y-2">
        <p>{proposal ? t("Save this as guild-runner.toml. Set the repository path for each agent and keep every agent ID unchanged.") : t("Save this as guild-runner.toml. Replace the repository path with the path to your Git repository. Keep the agent ID unchanged.")}</p>
        <p>{t("Already have a guild-runner.toml here? Copy only the [[agents]] parts into it and restart the runner.")}</p>
        <p>{t("To change an existing agent, edit name, description and offered_by in its [[agents]] section. Keep id unchanged and restart the runner.")}</p>
        <p>{t("Use owner for only you. With department, you, department members and people who own an agent in the same department can assign work. With workspace, everyone here can.")}</p>
        {agents.map(row => {
          const { program, access } = choices[row.id] ?? defaults(row);
          const change = (value: Runner) => setChoices(previous => ({ ...previous, [row.id]: value }));
          return <fieldset className="space-y-2" key={row.id}>
            {proposal && <Label asChild><legend className="[overflow-wrap:anywhere]"><bdi>{row.name}</bdi></legend></Label>}
            <div className="grid gap-2 sm:grid-cols-2">
              <Label className="block">{t("Coding tool")}
                <NativeSelect className="mt-1 w-full" value={program} onChange={e => change({ program: e.target.value === "codex" ? "codex" : "claude", access })}>
                  <option value="claude">{t("Claude Code")}</option><option value="codex">{t("Codex")}</option>
                </NativeSelect>
              </Label>
              <Label className="block">{t("Repository access")}
                <NativeSelect className="mt-1 w-full" value={access} onChange={e => change({ program, access: e.target.value === "edit" ? "edit" : "read" })}>
                  <option value="read">{t("Read only")}</option><option value="edit">{t("Read and edit")}</option>
                </NativeSelect>
              </Label>
            </div>
            {row.plan?.repository_access === "read" && <p>{t("The plan calls for read-only access.")}</p>}
            {row.plan?.repository_access === "edit" && access === "read" &&
              <p className="text-ask">{t("The plan calls for editing. Choose Read and edit to allow it.")}</p>}
            {access === "edit" && <p className="text-ask">{program === "codex"
              ? t("The tool can change files and may run commands without asking.")
              : t("The tool can change files without asking. It runs other commands only if you allow them.")}</p>}
            {program === "claude" && <p>{t("To let it run a command such as your tests, add this line below the program line.")}
              <code dir="ltr" className="mt-1 block type-code [overflow-wrap:anywhere]">{'arguments = ["--allowedTools", "Bash(npm test)"]'}</code></p>}
          </fieldset>;
        })}
        <pre dir="ltr" tabIndex={0} aria-label="guild-runner.toml" className="max-h-56 overflow-auto rounded-lg bg-field p-3 type-code">{content}</pre>
        <Button size="sm" onClick={async () => {
          try { await navigator.clipboard.writeText(content); setCopied({ content, ok: true }); }
          catch { setCopied({ content, ok: false }); }
        }}><Copy />{t("Copy settings")}</Button>
        <p role="status">{copied?.content === content && (copied.ok ? t("Copied") : t("Select the settings and copy them manually."))}</p>
      </li>
      <li>{t("Sign in to your coding tool. In the folder with the file, run these commands in order. Leave the runner open.")}
        <pre dir="ltr" className="mt-2 overflow-auto rounded-lg bg-field p-3 type-code">{"guild-runner sign-in\nguild-runner --check\nguild-runner"}</pre>
      </li>
    </ol>
  </div>;
}

function SettingsDialog({ board, close, ...destination }: { board: Board; close: () => void } & Destination) {
  const { t } = useCardTranslation();
  return <Dialog open onOpenChange={open => { if (!open) close(); }}>
    <DialogContent aria-describedby={undefined} className="max-h-[90dvh] overflow-y-auto">
      <DialogHeader><DialogTitle>{t("Connect your computer")}</DialogTitle></DialogHeader>
      <Settings board={board} {...destination} />
    </DialogContent>
  </Dialog>;
}

export function ConnectComputer({ board, name, showName, ...destination }: { board: Board; name?: string; showName?: boolean } & Destination) {
  const { t } = useCardTranslation();
  const [open, show] = useState(false);
  return <>
    <Button size="sm" variant="link" className="h-auto whitespace-normal px-0 text-left [overflow-wrap:anywhere]" onClick={() => show(true)}>
      {t("Connect your computer")}<span className={showName ? undefined : "sr-only"}> · <bdi>{destination.proposal ? t("One settings file for all agents on this computer") : name}</bdi></span>
    </Button>
    {open && <SettingsDialog board={board} {...destination} close={() => show(false)} />}
  </>;
}

function AdminHelp() {
  const { t } = useCardTranslation();
  return <p className="type-secondary">{t("Ask a workspace owner or administrator to connect your computer before you add an agent.")}</p>;
}

function AddFailure({ error }: { error: Error }) {
  const { t } = useCardTranslation();
  if (error instanceof ApiError && error.errorResponse.error === "connection_admin") return <AdminHelp />;
  return <p role="alert">{t("Couldn’t confirm the addition. Check the agent list before trying again.")}</p>;
}

const hecaKeys = z.object({ keys: z.array(z.object({ id: z.string().uuid(), name: z.string() })) });

function HecaChoice({ board, busy, submit }: { board: Board; busy: boolean; submit: (key: string) => void }) {
  const { t } = useCardTranslation();
  const options = useWorkspaceRead({ ...board, view: "computer" }, hecaKeys);
  const form = useAppForm({ defaultValues: { key: "" } });
  const selected = form.watch("key");
  return <form className="space-y-3" onSubmit={form.handleSubmit(({ key }) => submit(key))}>
    <p>{t("Open Settings in Heca and choose Share an agent. Come back here, refresh and choose its key.")}</p>
    <Label className="block">{t("Heca agent key")}
      <NativeSelect className="mt-1 w-full" disabled={busy || options.isFetching} required {...form.register("key")}>
        <option value="">{t("Choose a key")}</option>
        {options.data?.keys.map(k => <option key={k.id} value={k.id}>{k.name}</option>)}
      </NativeSelect>
    </Label>
    {options.error && <p role="alert">{t("Couldn’t load your keys.")}</p>}
    {options.data?.keys.length === 0 && <p role="status">{t("No Heca agents found yet.")}</p>}
    <div className="flex gap-2">
      <Button type="button" disabled={busy || options.isFetching} onClick={() => void options.refetch()}>{t("Refresh")}</Button>
      <Button type="submit" disabled={busy || !!options.error || options.isFetching || !options.data?.keys.some(k => k.id === selected)}>{t("Add agent")}</Button>
    </div>
  </form>;
}

function Permission() {
  const { t } = useCardTranslation();
  return <p className="type-secondary">{t("Only you can assign work to this agent. Agents on this computer can also give work to this workspace.")}</p>;
}

type Connection = { runtime_id: string; delivery_state: string; scopes: string[] };
export function AddComputer({ board, admin, runtimes, connections, more }: {
  board: Board; admin: boolean; runtimes: string[]; connections: Connection[]; more: boolean;
}) {
  const { t } = useCardTranslation();
  const [open, show] = useState(false);
  const [source, choose] = useState<"heca" | "command">();
  const form = useAppForm({ defaultValues: { name: "" } });
  const add = useWorkspaceChange(board);
  const connection = connections.find(c => c.runtime_id === runtimes[0]);
  const sufficient = connection && ["agents_manage", "work_perform", "work_create"].every(s => connection.scopes.includes(s));
  if (!open) {
    if (connection && (!["healthy", "retrying"].includes(connection.delivery_state) ||
      (!sufficient && connection.scopes.includes("unknown")))) {
      return <p className="type-secondary">{t("Check this computer’s workspace connection before adding an agent.")}</p>;
    }
    if (!admin && !sufficient) return more && runtimes.length && !connection ? null : <AdminHelp />;
  }
  const close = () => { show(false); choose(undefined); if (add.isSuccess) { add.reset(); form.reset(); } };
  return <>
    <Button size="sm" className="my-2 h-auto whitespace-normal text-left" onClick={() => show(true)}>{t("Add an agent from your computer")}</Button>
    <Dialog open={open} onOpenChange={next => { if (!next && !add.isPending) close(); }}>
      <DialogContent aria-describedby={undefined} className="max-h-[90dvh] overflow-y-auto">
        <DialogHeader><DialogTitle>{add.data ? t("Connect your computer") : t("Add an agent from your computer")}</DialogTitle></DialogHeader>
        {open && (add.data ? <Settings board={board} agent={add.data} /> : <>
          {!source ? <div className="grid gap-3">
            <Button className="h-auto whitespace-normal py-3" onClick={() => choose("heca")}>{t("I use the Heca app")}</Button>
            <Button className="h-auto whitespace-normal py-3" onClick={() => choose("command")}>{t("I use Claude Code or Codex on the command line")}</Button>
          </div> : <>
            <Permission />
            {source === "heca"
              ? <HecaChoice board={board} busy={add.isPending} submit={heca_key => add.mutate({ kind: "add_computer", heca_key })} />
              : <form className="space-y-3" onSubmit={form.handleSubmit(({ name }) => add.mutate({ kind: "add_computer", name: name.trim() }))}>
                <Label className="block">{t("Agent name")}
                  <Input required maxLength={100} disabled={add.isPending} className="mt-1" {...form.register("name")} />
                </Label>
                <Button type="submit" disabled={add.isPending || !form.watch("name").trim()}>{t("Add agent")}</Button>
              </form>}
            {add.error && <AddFailure error={add.error} />}
            <Button variant="ghost" disabled={add.isPending} onClick={() => { choose(undefined); add.reset(); }}>{t("Back")}</Button>
          </>}
        </>)}
      </DialogContent>
    </Dialog>
  </>;
}

type ChatProps = { proposal: string; conversation?: string; replyTurn?: string; disabled?: boolean; deny?: () => Promise<unknown> };
function Review({ session, proposal, conversation, replyTurn, disabled, deny }: ChatProps & { session: Session }) {
  const { t } = useCardTranslation();
  const client = useQueryClient();
  const query = useWorkspaceRead({ ...session, view: "computer", filters: { proposal } }, preview, { staleTime: Infinity });
  const add = useWorkspaceChange(session);
  const blocked = useContext(DecisionCardInteractionBlocked);
  const [declining, decline] = useState(false);
  const [failed, fail] = useState(false);
  const [closed, close] = useState(false);
  const busy = disabled || blocked || declining || add.isPending || query.isFetching;
  const cancel = deny && <Button variant="ghost" disabled={busy} onClick={async () => {
    decline(true);
    try { await deny(); } catch { fail(true); } finally { decline(false); }
  }}>{t("Deny")}</Button>;
  const row = query.data;
  if (add.error) return <><AddFailure error={add.error} />{cancel}</>;
  if (failed || query.error || (row && (conversation && conversation !== row.conversation || !!(row.add || row.heca) !== !!deny))) {
    return <>{t("This request is unavailable. Ask NyxBot again.")}{cancel}</>;
  }
  if (!row) return <p role="status">{t("Loading…")}</p>;
  if (row.turn_id && row.turn_id !== replyTurn) return null;
  const agents = row.agents?.filter(a => row.owner_requested_settings || a.never_connected !== false);
  if (row.agents?.length && !agents?.length) return null;
  const board = { ...session, workspace: row.workspace };
  if (add.data && closed) return <ConnectComputer board={board} agent={add.data} name={row.add ?? ""} showName />;
  if (add.data) return <SettingsDialog board={board} agent={add.data} close={() => {
    close(true);
    void client.invalidateQueries({ queryKey: nyxBotQueryKeys.history(session.user, row.conversation) });
    void client.invalidateQueries({ queryKey: nyxBotQueryKeys.threads(session.user) });
  }} />;
  return <>
    <p className="type-body-strong"><bdi>{row.name}</bdi></p>
    {agents?.map(a => <ConnectComputer key={a.id} board={board} agent={a.id} name={a.name} showName />)}
    {row.agents?.length === 0 && <p>{t("You have no computer agents here. Ask NyxBot to add one.")}</p>}
    {row.heca && <>
      <Permission />
      <HecaChoice board={board} busy={busy} submit={heca_key => add.mutate({ kind: "add_computer", heca_key, proposal })} />
      {cancel}
    </>}
    {row.add && <>
      <p>{t("Add an agent from your computer")} · <bdi>{row.add}</bdi></p>
      <Permission />
      <Button disabled={busy} onClick={() => add.mutate({ kind: "add_computer", proposal })}>{t("Add agent")}</Button>
      {cancel}
    </>}
  </>;
}

export function ComputerDecision(props: ChatProps) {
  const { language } = useCardTranslation();
  const user = useAuthStore(state => state.user?.id);
  const revision = getAssistantIdentityRevision();
  if (!user) return null;
  return <div lang={language} className="space-y-2 rounded-xl border border-line bg-box p-4 type-body [overflow-wrap:anywhere] empty:hidden">
    <Review key={JSON.stringify([user, revision, props.proposal])} session={{ user, revision }} {...props} />
  </div>;
}
