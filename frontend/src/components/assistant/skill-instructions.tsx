import { useContext, useState } from "react";
import { useSkillInstructions } from "@/hooks/use-agent-skills";
import type { AgentSkill } from "@/schemas/agent-skills";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { GroupedList, GroupedRow } from "@/components/ui/grouped-list";
import { NativeSelect } from "@/components/ui/native-select";
import { GroupedDetailContext } from "@/lib/grouped-detail";

/** Package contents stay plain text, including HTML and executable source. */
export function SkillInstructions({
  agentId,
  pin,
}: {
  readonly agentId: string;
  readonly pin: AgentSkill;
}) {
  useUiTranslation();
  const [open, setOpen] = useState(false);
  const { visible } = useContext(GroupedDetailContext);
  return (
    <div className="space-y-3">
      <GroupedList>
        <GroupedRow asChild interactive>
          <button
            type="button"
            aria-expanded={open}
            onClick={() => setOpen(!open)}
          >
            {translateUi(open ? "Hide instructions" : "View instructions")}
          </button>
        </GroupedRow>
      </GroupedList>
      {open && visible ? (
        <InstructionFiles agentId={agentId} pin={pin} />
      ) : null}
    </div>
  );
}

/** Unmount the read observer when hidden so its request and cache are released. */
function InstructionFiles({
  agentId,
  pin,
}: {
  readonly agentId: string;
  readonly pin: AgentSkill;
}) {
  useUiTranslation();
  const [path, setPath] = useState("SKILL.md");
  const result = useSkillInstructions(agentId, pin);
  const data = result.data;
  const file = data?.files.find((item) => item.path === path);
  return (
    <section
      aria-label={translateUi("Skill instructions")}
      className="min-w-0 space-y-3 p-4"
    >
      <p className="type-secondary text-text-tertiary">
        {translateUi(
          "Read-only instructions from the pinned version. Viewing files does not create a draft.",
        )}
      </p>
      {result.isPaused ? (
        <p role="status">
          {translateUi(
            "Waiting for a connection to verify these instructions.",
          )}
        </p>
      ) : result.isFetching ? (
        <p role="status">{translateUi("Loading instructions…")}</p>
      ) : result.error ? (
        <p role="alert" className="text-destructive">
          {translateUi(result.error.message)}
        </p>
      ) : data ? (
        <>
          <p className="type-body break-words">
            {data.reference.name} · {data.reference.version}
          </p>
          {data.author ? (
            <p className="type-secondary break-words text-text-tertiary">
              {data.author.name}
              {data.author.id ? ` · ${data.author.id}` : null}
            </p>
          ) : null}
          <p className="type-code break-all">{data.reference.sha256}</p>
          <NativeSelect
            aria-label={translateUi("Skill file")}
            value={path}
            onChange={(event) => setPath(event.target.value)}
          >
            {data.files.map((item) => (
              <option key={item.path} value={item.path}>
                {item.path}
              </option>
            ))}
          </NativeSelect>
          {file?.content != null ? (
            <pre className="type-code whitespace-pre-wrap break-words">
              {file.content}
            </pre>
          ) : (
            <p className="type-secondary text-text-tertiary">
              {translateUi("Binary file; text preview is unavailable.")}
            </p>
          )}
        </>
      ) : null}
    </section>
  );
}
