import { useGroupedForm } from "@/lib/grouped-form";
import { Card, CardHeader, CardTitle, CardContent } from "@/components/ui/card";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import {
  BillingProfileFields,
  BillingProfileFeedback,
  BillingProfileStatus,
  useBillingProfileEditor,
} from "./billing-profile-fields";

export function BillingProfileCard({ ownerId }: { ownerId?: string }) {
  useUiTranslation();
  const editor = useBillingProfileEditor(ownerId);
  const coordinated = useGroupedForm({
    label: translateUi("Billing & invoice details"),
    dirty: editor.form.formState.isDirty,
    pending: editor.busy,
    save: async () => {
      await editor.save();
    },
    discard: editor.discard,
  });
  return (
    <Card>
      <CardHeader>
        <CardTitle>{translateUi("Billing & invoice details")}</CardTitle>
      </CardHeader>
      <CardContent className="space-y-4">
        {editor.query.isLoading ? (
          <Skeleton className="h-32 w-full" />
        ) : (
          editor.query.data && (
            <>
              <BillingProfileStatus profile={editor.query.data} />
              <BillingProfileFields form={editor.form} disabled={editor.busy} />
              {!coordinated && (
                <div className="flex flex-wrap justify-end gap-2">
                  <Button
                    type="button"
                    variant="outline"
                    disabled={editor.busy || !editor.form.formState.isDirty}
                    onClick={editor.discard}
                  >
                    {translateUi("Discard")}
                  </Button>
                  <Button
                    type="button"
                    variant="primary"
                    isLoading={editor.busy}
                    disabled={editor.busy || !editor.form.formState.isDirty}
                    onClick={() => void editor.save()}
                  >
                    {translateUi("Save billing details")}
                  </Button>
                </div>
              )}
            </>
          )
        )}
        <BillingProfileFeedback editor={editor} />
      </CardContent>
    </Card>
  );
}
