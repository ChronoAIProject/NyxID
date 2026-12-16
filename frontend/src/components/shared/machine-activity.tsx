import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { friendlyTime, fullTime } from "@/lib/friendly-time";
import { cn } from "@/lib/utils";
import { Label } from "@/components/ui/label";
import { useState } from "react";
import { createPortal } from "react-dom";
import { AssistantButton } from "@/components/assistant/ui/button";
import { useMachineActivity } from "@/hooks/use-machine-activity";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { AgentAvatar } from "@/components/assistant/nyxbot-agent-avatar";

/** "shell.exec" → "Shell · exec"; "completed" → "Completed". */
const plain = (value: string) =>
  value.replaceAll("_", " ").replace(/^./, (c) => c.toUpperCase());

export function MachineActivity({
  nodeId,
  actionsTarget,
}: {
  readonly nodeId: string;
  /** Inside a side panel: the footer the paging buttons render into. */
  readonly actionsTarget?: HTMLElement | null;
}) {
  useUiTranslation();
  const [agent, setAgent] = useState("");
  const [cursors, setCursors] = useState<string[]>([]);
  const before = cursors.at(-1);
  const query = useMachineActivity(nodeId, agent, before);
  const agents = query.data?.agents ?? [];
  const machineName =
    query.data?.machine_name?.trim() || `Machine ${nodeId.slice(0, 8)}`;
  function selectAgent(value: string) {
    setAgent(value === "all" ? "" : value);
    setCursors([]);
  }
  const paging = (
    <>
      <AssistantButton
        variant="quiet"
        disabled={!cursors.length}
        onClick={() => setCursors(cursors.slice(0, -1))}
      >{translateUi("Previous")}</AssistantButton>
      <AssistantButton
        variant="quiet"
        disabled={!query.data?.next_cursor}
        onClick={() => {
          if (query.data?.next_cursor)
            setCursors([...cursors, query.data.next_cursor]);
        }}
      >{translateUi("Next")}</AssistantButton>
    </>
  );
  return (
    <div className={cn("min-h-0 space-y-4", actionsTarget === undefined && "overflow-auto p-5")}>
      <p className="type-secondary text-muted-foreground">{translateUi("Actions, agents and outcomes only. Commands, file paths, page contents and private conversations are not shown.")}</p>
      <div className="space-y-1 text-13">
        <Label htmlFor="machine-activity-agent">{translateUi("Agent")}</Label>
        <Select value={agent || "all"} onValueChange={selectAgent}>
          <SelectTrigger
            id="machine-activity-agent"
            aria-label={translateUi("Filter by agent")}
          >
            <SelectValue placeholder={translateUi("All agents")} />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="all">{translateUi("All agents")}</SelectItem>
            {agents.map((option) => (
              <SelectItem key={option.id} value={option.id}>
                {option.display_name?.trim()
                  ? translateUi("{{display_name}} (@{{name}})", { display_name: option.display_name, name: option.name })
                  : translateUi("@{{name}}", { name: option.name })}
              </SelectItem>
            ))}
            <SelectItem value="unknown">{translateUi("Unknown (older node)")}</SelectItem>
          </SelectContent>
        </Select>
      </div>
      {query.isPending && <p role="status">{translateUi("Loading activity…")}</p>}
      {query.error && <p role="alert">{translateUi("Could not load machine activity.")}</p>}
      {query.data?.entries.length === 0 && (
        <p role="status">{translateUi("No activity for this selection.")}</p>
      )}
      <ol className="space-y-3">
        {query.data?.entries.map((entry) => {
          const namedAgent = agents.find((item) => item.id === entry.agent_id);
          return (
            <li
              key={entry.id}
              className="min-w-0 space-y-1 rounded-xl border border-line p-3.5 type-secondary"
            >
              <div className="flex flex-wrap justify-between gap-2">
                <span className="type-row-title text-foreground">
                  {plain(entry.action.replaceAll(".", " · "))}
                </span>
                <span className={entry.outcome === "failed" ? "text-stop" : entry.outcome === "completed" ? "text-done" : "text-muted-foreground"}>
                  {translateUi(plain(entry.outcome))}
                </span>
              </div>
              <div className="flex min-w-0 items-center gap-2 text-muted-foreground">
                {namedAgent && <AgentAvatar agent={namedAgent} size="sm" />}
                <span className="min-w-0 break-words">
                  {namedAgent
                    ? namedAgent.display_name?.trim()
                      ? translateUi("{{display_name}} (@{{name}})", { display_name: namedAgent.display_name, name: namedAgent.name })
                      : translateUi("@{{name}}", { name: namedAgent.name })
                    : entry.agent_id
                      ? translateUi("Agent unavailable")
                      : translateUi("Unknown (older node)")}
                </span>
              </div>
              <p className="break-words text-muted-foreground">{machineName}</p>
              <time
                className="text-muted-foreground"
                dateTime={entry.created_at}
                title={fullTime(entry.created_at)}
              >
                {friendlyTime(entry.created_at) ?? entry.created_at}
              </time>
              {entry.exit_code !== null && (
                <span className="ml-2">{translateUi("Exit ")}{entry.exit_code}</span>
              )}
              {(namedAgent || !entry.agent_id) && (
                <div>
                  <AssistantButton
                    variant="text"
                    className="-ml-[9px] text-foreground"
                    onClick={() => {
                      selectAgent(entry.agent_id ?? "unknown");
                    }}
                  >{translateUi("Show this agent")}</AssistantButton>
                </div>
              )}
              <details className="pt-1 text-muted-foreground">
                <summary className="cursor-pointer">{translateUi("Correlation IDs")}</summary>
                <dl className="space-y-1 break-all pt-2">
                  {[
                    ["Machine", nodeId],
                    ["Agent", entry.agent_id],
                    ["Acting person", entry.actor_id],
                    ["Operation", entry.operation_id],
                    ["Activity", entry.activity_id],
                    ["Job", entry.job_id],
                  ]
                    .filter(([, value]) => value)
                    .map(([key, value]) => (
                      <div key={key}>
                        <dt className="font-medium">{key}</dt>
                        <dd>{value}</dd>
                      </div>
                    ))}
                </dl>
              </details>
            </li>
          );
        })}
      </ol>
      {actionsTarget === undefined ? (
        <div className="flex gap-2">{paging}</div>
      ) : actionsTarget ? (
        createPortal(paging, actionsTarget)
      ) : null}
    </div>
  );
}
