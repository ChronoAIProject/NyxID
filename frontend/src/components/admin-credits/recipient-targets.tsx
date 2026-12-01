import { useUiTranslation } from "@/i18n/use-ui-translation";
import { useFormContext } from "react-hook-form";
import type { BillingTargetKind } from "@/schemas/billing-credits";
import {
  FormControl,
  FormDescription,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
} from "@/components/ui/form";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { GroupPicker, OrgPicker, UserPicker } from "./credit-pickers";

type RecipientTargetValues = {
  allow_org_transfer?: boolean;
  target_kind: BillingTargetKind;
  target_user_ids: string[];
  target_org_ids?: string[];
  target_group_ids?: string[];
};

/** All credit dialogs provide these recipient fields through their Form. */
export function RecipientTargetFields({
  description,
  onLookupBlocked,
}: {
  readonly description?: string;
  readonly onLookupBlocked?: (blocked: boolean) => void;
}) {
  const { t } = useUiTranslation();
  const form = useFormContext<RecipientTargetValues>();
  const targetKind: BillingTargetKind = form.watch("target_kind");
  return (
    <>
      <FormField
        control={form.control}
        name="target_kind"
        render={({ field }) => (
          <FormItem>
            <FormLabel>{t("Recipients")}</FormLabel>
            <Select
              value={field.value}
              onValueChange={(value) => {
                field.onChange(value);
                onLookupBlocked?.(false);
                if (value !== "selected_users") {
                  form.setValue("target_user_ids", []);
                  if (form.getValues("allow_org_transfer"))
                    form.setValue("allow_org_transfer", false);
                }
                if (value !== "org_members")
                  form.setValue("target_org_ids", []);
                if (value !== "groups") form.setValue("target_group_ids", []);
              }}
            >
              <FormControl>
                <SelectTrigger>
                  <SelectValue />
                </SelectTrigger>
              </FormControl>
              <SelectContent>
                <SelectItem value="all_users">
                  {t("All billing owners")}
                </SelectItem>
                <SelectItem value="selected_users">
                  {t("Selected owners")}
                </SelectItem>
                <SelectItem value="org_members">
                  {t("Organization members")}
                </SelectItem>
                <SelectItem value="groups">{t("Group members")}</SelectItem>
              </SelectContent>
            </Select>
            {description ? (
              <FormDescription className="text-13">
                {description}
              </FormDescription>
            ) : null}
            <FormMessage />
          </FormItem>
        )}
      />
      <p className="text-13 text-muted-foreground">
        {targetKind === "org_members"
          ? t(
              "Every person in the selected organizations receives the benefit on their personal wallet, including viewers.",
            )
          : targetKind === "groups"
            ? t(
                "Every person directly in the selected groups receives the benefit on their personal wallet.",
              )
            : targetKind === "selected_users"
              ? t(
                  "Select a person for their personal wallet, or an organization for its shared wallet.",
                )
              : t("All active person and organization wallets.")}
      </p>
      {targetKind === "org_members" ? (
        <FormField
          control={form.control}
          name="target_org_ids"
          render={({ field }) => (
            <FormItem>
              <FormLabel>{t("Organizations")}</FormLabel>
              <FormControl>
                <OrgPicker
                  onBlockedChange={onLookupBlocked}
                  selected={field.value ?? []}
                  onChange={field.onChange}
                />
              </FormControl>
              <FormMessage />
            </FormItem>
          )}
        />
      ) : null}
      {targetKind === "groups" ? (
        <FormField
          control={form.control}
          name="target_group_ids"
          render={({ field }) => (
            <FormItem>
              <FormLabel>{t("Groups")}</FormLabel>
              <FormControl>
                <GroupPicker
                  onBlockedChange={onLookupBlocked}
                  selected={field.value ?? []}
                  onChange={field.onChange}
                />
              </FormControl>
              <FormMessage />
            </FormItem>
          )}
        />
      ) : null}
      {targetKind === "selected_users" ? (
        <FormField
          control={form.control}
          name="target_user_ids"
          render={({ field }) => (
            <FormItem>
              <FormLabel>{t("Owners")}</FormLabel>
              <FormControl>
                <UserPicker
                  onBlockedChange={onLookupBlocked}
                  selected={field.value}
                  onChange={field.onChange}
                />
              </FormControl>
              <FormMessage />
            </FormItem>
          )}
        />
      ) : null}
    </>
  );
}
