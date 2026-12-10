import type { UseQueryResult } from "@tanstack/react-query";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import type { AttachedSkillPreview } from "@/schemas/agent-skills";

/** Owner package preview; does not verify agent runtime access. */
export function SkillPreviewResult({
  result,
}: {
  readonly result: UseQueryResult<AttachedSkillPreview>;
}) {
  useUiTranslation();
  if (result.isFetching) {
    return (
      <p role="status" className="text-13 text-text-tertiary">{translateUi("Checking skill access…")}</p>
    );
  }
  if (result.error) {
    return (
      <p role="alert" className="text-13 text-destructive">{translateUi("Could not read skill: ")}{result.error.message}
      </p>
    );
  }
  const data = result.data;
  if (!data) return null;
  if (!data.readable) {
    return (
      <p role="status" className="text-13 text-warning">
        {data.name} {data.version}{translateUi(" is disabled, so the agent does not read it. Enable it to use it again.")}</p>
    );
  }
  return (
    <div role="status" className="space-y-1">
      <p className="text-13 text-foreground">
        {translateUi("Package readable for you: {{name}} {{version}} ({{size}} bytes).", {
          name: data.name,
          version: data.version,
          size: data.size_bytes.toLocaleString(getFormattingLocale()),
        })}
      </p>
      <p className="text-13 text-foreground">
        {translateUi("This preview does not verify the agent's access when it runs.")}
      </p>
      {data.excerpt ? (
        <pre
          aria-label={`${data.name} SKILL.md excerpt`}
          className="max-h-60 overflow-auto whitespace-pre-wrap break-words py-2 text-14"
        >
          {data.excerpt}
        </pre>
      ) : null}
    </div>
  );
}
