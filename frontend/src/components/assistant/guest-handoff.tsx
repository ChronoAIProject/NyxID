import { zodResolver } from "@hookform/resolvers/zod";
import { Save, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useAppForm } from "@/components/ui/form";
import { GroupedList, GroupedInput, GroupedRow, GroupedSelectTrigger } from "@/components/ui/grouped-list";
import { Select, SelectContent, SelectItem, SelectValue } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { destinationSchema, useGuestHandoff, type HandoffSettings } from "@/hooks/use-guest-handoff";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";

export function GuestHandoff({ agentId, disabled }: { readonly agentId: string; readonly disabled: boolean }) {
  useUiTranslation();
  const { query, update } = useGuestHandoff(agentId);
  const settings = query.data;
  if (!settings || (!settings.destination && !settings.eligible)) return null;
  return (
    <HandoffForm
      key={JSON.stringify([agentId, settings.destination])}
      settings={settings}
      disabled={disabled || update.isPending}
      error={update.isError}
      submit={update.mutate}
    />
  );
}

function HandoffForm({ settings, disabled, error, submit }: {
  readonly settings: HandoffSettings;
  readonly disabled: boolean;
  readonly error: boolean;
  readonly submit: (value: HandoffSettings["destination"]) => void;
}) {
  const form = useAppForm({
    resolver: zodResolver(destinationSchema),
    defaultValues: settings.destination ?? { node_id: "", directory: "", include_text: false },
    mode: "onChange",
  });
  const machine = form.watch("node_id");
  const available = settings.machines.some((m) => m.id === machine);
  const editable = settings.enabled && settings.eligible && settings.machines.length > 0;
  return (
    <GroupedList title={translateUi("Guest file handoff")}
      footer={translateUi("Files and message text from guest chats are untrusted. Use a dedicated folder.")}>
      {settings.failure && (
        <GroupedRow title={translateUi("Last handoff failed")} description={settings.failure} />
      )}
      {!editable && (
        <GroupedRow title={settings.eligible ? translateUi("No compatible files machine online") : translateUi("Guest handoff paused")} />
      )}
      <GroupedRow title={translateUi("Destination machine")} accessory={
        <Select value={machine} disabled={disabled || !editable} onValueChange={(id) => form.setValue("node_id", id)}>
          <GroupedSelectTrigger aria-label={translateUi("Destination machine")}>
            <SelectValue placeholder={translateUi("Select a machine")} />
          </GroupedSelectTrigger>
          <SelectContent>
            {machine && !available && <SelectItem value={machine} disabled>{machine}</SelectItem>}
            {settings.machines.map(({ id, name }) => <SelectItem key={id} value={id}>{name}</SelectItem>)}
          </SelectContent>
        </Select>
      } />
      <GroupedRow title={translateUi("Existing folder")} accessory={
        <GroupedInput aria-label={translateUi("Existing folder")} placeholder="/workspace/inbox"
          disabled={disabled || !editable} maxLength={1024} {...form.register("directory")} />
      } />
      <GroupedRow title={translateUi("Include text-only messages")} accessory={
        <Switch aria-label={translateUi("Include text-only messages")} disabled={disabled || !editable}
          checked={form.watch("include_text")} onCheckedChange={(checked) => form.setValue("include_text", checked)} />
      } />
      {error && <p role="alert" className="px-4 py-2 text-13 text-destructive">{translateUi("Handoff settings could not be updated. Check the machine and folder.")}</p>}
      <div className="flex flex-wrap justify-end gap-2 p-3">
        {settings.destination && (
          <Button type="button" variant="outline" size="sm" disabled={disabled} onClick={() => submit(null)}>
            <Trash2 />{translateUi("Clear handoff")}
          </Button>
        )}
        {editable && (
          <Button type="button" size="sm" onClick={form.handleSubmit((value) => submit(value))}
            disabled={disabled || !available || !form.formState.isDirty || !form.formState.isValid}>
            <Save />{translateUi("Save handoff")}
          </Button>
        )}
      </div>
    </GroupedList>
  );
}
