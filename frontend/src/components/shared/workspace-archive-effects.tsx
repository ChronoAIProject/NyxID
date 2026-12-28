import type { translateUi } from "@/i18n/use-ui-translation";

export function WorkspaceArchiveEffects({ t }: { t: typeof translateUi }) {
  return <div className="space-y-2">
    <p>{t("Running and queued work can continue. Close open work first if you want it to stop.")}</p>
    <p>{t("Open invitations end. Workspace questions are withdrawn. Questions on individual work items stay open.")}</p>
    <p>{t("Computers stay connected. Agents shared through NyxID lose access and may need confirmation after restore.")}</p>
    <p>{t("New work stops. Schedules skip missed times and webhook messages are lost while archived.")}</p>
  </div>;
}
