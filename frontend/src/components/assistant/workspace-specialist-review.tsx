import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { ACCESS_MODE_LABEL, assignmentLabels } from "@/lib/assistant/nyxbot-labels";
import type { SpecialistRequest } from "@/schemas/workspace-request";
import { ASSISTANT_BOX } from "./ui/surfaces";
import { WorkspaceAssignment } from "./workspace-assignment";

export function SpecialistReview({ entry, waiting, pending, refused, pick }: {
  entry: SpecialistRequest;
  waiting: boolean;
  pending: boolean;
  refused: boolean;
  pick: (id: string) => void;
}) {
  const { current, body, retained } = entry;
  const tools = { off: t("Receive work only"), read: t("Read work and agents"), read_and_create: t("Read and create work") };
  const labels = assignmentLabels();
  const access = entry.operation === "shareSpecialist" ? entry.body.access : entry.current.access;
  const choices = entry.operation === "shareSpecialist" && entry.choices;
  return <article className={`${ASSISTANT_BOX} space-y-3 p-4 type-body`}>
    <div>
      <h2 className="type-assistant-row-title">
        {entry.agent_name && <><bdi>{entry.agent_name}</bdi> · </>}<bdi>{entry.workspace_name}</bdi>
      </h2>
      <p className="type-secondary text-muted-foreground">{t("Workspace")} · <bdi>{entry.workspace_id}</bdi></p>
      {entry.agent_id && <p className="type-secondary text-muted-foreground"><bdi>{t("Agent · {{id}}", { id: entry.agent_id })}</bdi></p>}
      {entry.model && <p className="type-secondary text-muted-foreground">{t("Model")} · <bdi>{entry.model === "Default model" ? t("Default model") : entry.model}</bdi></p>}
    </div>
    {waiting && choices && (choices.length ? <Label className="block space-y-1 text-foreground">
      <span>{t("Choose a specialist")}</span>
      <NativeSelect value={entry.agent_id ?? ""} disabled={pending} onChange={event => pick(event.target.value)}>
        <option value="" disabled>{t("Choose a specialist")}</option>
        {choices.map(choice => <option key={choice.id} value={choice.id} disabled={choice.unavailable}>
          {choice.reason_code === "model_unavailable" ? t("{{name}} (model unavailable)", { name: choice.name })
            : choice.unavailable ? t("{{name}} (not available now)", { name: choice.name }) : choice.name}
        </option>)}
      </NativeSelect>
    </Label> : <p>{t("No specialists are available to share.")}</p>)}
    {waiting && current !== undefined && <div className="border-t border-line pt-3">
      <h3 className="type-body-strong">{t("Now")}</h3>
      {current ? <>
        <p>{t("Workspace tools")} · {tools[current.tools]}</p>
        <p>{t("Who can assign work")} · {labels[current.access]}</p>
      </> : <p>{t("Not shared with this workspace")}</p>}
    </div>}
    <div className="space-y-1 border-t border-line pt-3">
      {waiting && <h3 className="type-body-strong">{t("Proposed change")}</h3>}
      {refused && !retained && <>
        {current === null && <p>{t("Not shared with this workspace")}</p>}
        <h3 className="type-body-strong">{t("Not applied")}</h3>
      </>}
      {retained && <h3 className="type-body-strong">{t("Saved in NyxID")}</h3>}
      <p>{t("Workspace tools")} · {tools[retained?.tools ?? body.tools]}</p>
      {retained && retained.tools !== body.tools && <p>{t("Not applied")} · {tools[body.tools]}</p>}
      {waiting && entry.operation === "changeSpecialistTools" && <p>{t("Only the workspace tools will change.")}</p>}
      {waiting ? <WorkspaceAssignment value={access} nyxbot={false} />
        : <p>{t("Who can assign work")} · {labels[retained?.access ?? access]}</p>}
      {retained && retained.access !== access && <p>{t("Not applied")} · {labels[access]}</p>}
    </div>
    {waiting && <div className="space-y-2 type-body text-text-secondary">
      {body.tools === "read_and_create" ? <p>{t("It can look up agents, read work and assign parts of its tasks to other agents.")}</p>
        : body.tools === "read" ? <p>{t("This specialist can look up agents and read work, but cannot create work.")}</p>
          : <p>{t("This specialist can receive assignments but cannot look up or create work.")}</p>}
      {entry.mode && <p>{t("Permission mode: {{mode}}.", { mode: ACCESS_MODE_LABEL[entry.mode] })} {entry.mode === "nyxmode"
        ? t("It asks before sensitive or destructive actions.") : entry.mode === "ask_every_time"
          ? t("It asks before making changes.") : t("It acts within its permissions. Some services still require approval.")}</p>}
      {current === null && <>
        <p>{t("People in this workspace see the agent’s name, description and who owns it. They can’t see your chats or its notes.")}</p>
        <p>{t("The workspace keeps work history after you stop sharing.")}</p>
      </>}
    </div>}
  </article>;
}
