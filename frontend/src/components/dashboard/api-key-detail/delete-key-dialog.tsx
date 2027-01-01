import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";

import { useNavigate } from "@tanstack/react-router";
import type { ApiKey } from "@/types/api";
import { useDeleteApiKey } from "@/hooks/use-api-keys";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { toast } from "sonner";

export function DeleteKeyDescription({ apiKey }: { readonly apiKey: ApiKey }) {
  const { t } = useUiTranslation();
  return (
    <DialogDescription>
      {t("Are you sure you want to revoke \"")}{apiKey.name}{t("\"? This action cannot be undone and any applications using this key will stop working.")}
      {apiKey.created_by_app && (
        <span className="mt-1 block [overflow-wrap:anywhere]">
          {t("{{app}} will no longer be able to renew this key.", { app: apiKey.created_by_app.name })}
        </span>
      )}
    </DialogDescription>
  );
}

export function DeleteKeyDialog({
  open,
  onOpenChange,
  apiKey,
}: {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly apiKey: ApiKey;
}) {
  const { t } = useUiTranslation();
  const navigate = useNavigate();
  const deleteMutation = useDeleteApiKey();

  async function handleDelete() {
    try {
      await deleteMutation.mutateAsync(apiKey.id);
      toast.success(translateUi("API key revoked"));
      void navigate({ to: "/keys", search: { tab: "nyxid" } });
    } catch {
      toast.error(translateUi("Failed to revoke key"));
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("Revoke API Key")}</DialogTitle>
          <DeleteKeyDescription apiKey={apiKey} />
        </DialogHeader>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>{t("Cancel")}</Button>
          <Button
            variant="destructive"
            onClick={() => void handleDelete()}
            disabled={deleteMutation.isPending}
          >{t("Revoke Key")}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
