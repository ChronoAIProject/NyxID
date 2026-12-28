import { z } from "zod";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { RecordView } from "./workspace-account-deletion";

export function MissingRole({ role }: { role: string }) {
  return <p role="alert">{role
    ? t("Workspaces requires the operator role “{{role}}”. Your account doesn’t have it.", { role })
    : t("The operator role for Workspaces isn’t configured.")}</p>;
}

export function OwnerInput({ row, value, change }: { row: RecordView; value: string; change: (id: string) => void }) {
  return <Label className="block space-y-1">
    <span>{t("Choose a member who can sign in.")}</span>
    <bdi className="block">{row.workspace_id}</bdi>
    <Input placeholder={t("NyxID account ID")} value={value} maxLength={36}
      onChange={event => change(event.target.value.trim())} />
    {value && !z.uuid().safeParse(value).success && <span role="alert">{t("Enter a valid NyxID account ID.")}</span>}
  </Label>;
}
