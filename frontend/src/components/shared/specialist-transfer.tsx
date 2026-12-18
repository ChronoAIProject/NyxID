import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import type { SpecialistManifest } from "@/types/ownership-transfers";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";

export function SpecialistReview({ manifest, mappings, onChange, disabled }: {
  readonly manifest: SpecialistManifest;
  readonly mappings?: Record<string, string>;
  readonly onChange?: (value: Record<string, string>) => void;
  readonly disabled?: boolean;
}) {
  useUiTranslation();
  return (
    <div className="space-y-3 break-words text-14">
      <h4 className="type-row-title">{manifest.display_name ?? manifest.name}</h4>
      <p>{manifest.specialty}</p>
      <p className="whitespace-pre-wrap">{manifest.description}</p>
      {manifest.persona && <p className="whitespace-pre-wrap">{translateUi("Persona")} · {manifest.persona}</p>}
      {manifest.voice_instructions && <p className="whitespace-pre-wrap">{translateUi("Voice instructions")} · {manifest.voice_instructions}</p>}
      {manifest.avatar && <p>{translateUi("Avatar")} · {manifest.avatar.template}</p>}
      <p>{translateUi("Model")} · {manifest.model}
        {manifest.model_fallback && <span className="block text-muted-foreground">{translateUi("Model unavailable. The default model will be used.")}</span>}
      </p>
      <p>{manifest.include_memory
        ? translateUi("Memory notes included: {{count}}", { count: manifest.memory_count })
        : translateUi("Memory notes excluded: {{count}}", { count: manifest.memory_count })}</p>
      <p>{translateUi("Conversation history stays with the current owner.")}</p>
      {manifest.skills.length > 0 && <section>
        <h4 className="type-row-title">{translateUi("Skills")}</h4>
        {manifest.skills.map((skill) => <p key={skill.name}>{skill.name} · {skill.version}{skill.visible !== undefined && <> · {skill.visible ? translateUi("Available") : translateUi("Unavailable")}</>}</p>)}
      </section>}
      {manifest.grants.length > 0 && <section className="space-y-2">
        <h4 className="type-row-title">{translateUi("Grants")}</h4>
        {manifest.grants.map((grant) => (
          <div key={grant.id} className="space-y-1">
            <p>{grant.name} · {grant.outcome === "recipient" ? translateUi("Reviewed by recipient") : grant.outcome === "keep" ? translateUi("Keep") : grant.outcome === "map" ? translateUi("Map connection") : translateUi("Drop")}</p>
            {grant.outcome !== "drop" && <p className="text-13 text-muted-foreground">
              {translateUi("Operations")} · {grant.operations ?? translateUi("All")}
              {grant.guest_level && <> · {translateUi("Guest access")} · {translateUi(grant.guest_level)} · {grant.guest_operations ?? translateUi("All")}</>}
            </p>}
            {grant.outcome === "map" && mappings && onChange && <>
              <Label htmlFor={grant.id}>{translateUi("Destination connection")}</Label>
              <Select disabled={disabled} value={mappings[grant.id] ?? "drop"} onValueChange={(value) => {
                const next = { ...mappings };
                if (value === "drop") delete next[grant.id];
                else next[grant.id] = value;
                onChange(next);
              }}>
                <SelectTrigger id={grant.id}><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="drop">{translateUi("Drop")}</SelectItem>
                  {grant.targets.map((target) => <SelectItem key={target.id} value={target.id}
                    disabled={Object.values(mappings).includes(target.id) && mappings[grant.id] !== target.id}>
                    {target.slug} · {target.id}
                  </SelectItem>)}
                </SelectContent>
              </Select>
            </>}
          </div>
        ))}
      </section>}
      {manifest.bots.length > 0 && <section className="space-y-1">
        <h4 className="type-row-title">{translateUi("Channel bots")}</h4>
        {manifest.bots.map((bot) => <p key={bot.id}>{bot.label} · {bot.platform} · {translateUi("Routes to retire: {{count}}", { count: bot.routes_to_retire })}
          {bot.moves_oauth_credential && <span className="block">{translateUi("The dedicated X connection moves with the bot.")}</span>}
        </p>)}
        <p>{translateUi("Sender verification and private routes reset. Chat history stays behind.")}</p>
        {manifest.organization && <p>{translateUi("New organization guest defaults apply. The organization pays for guest usage.")}</p>}
      </section>}
    </div>
  );
}
