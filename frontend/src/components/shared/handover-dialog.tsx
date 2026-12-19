import { Label } from "@/components/ui/label";
import { useState } from "react";
import { ArrowRightLeft } from "lucide-react";
import { toast } from "sonner";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { useHandoverAccess, useHandoverDialog, type Selection } from "@/hooks/use-handovers";
import type { HandoverManifest } from "@/types/ownership-transfers";
import { Button } from "@/components/ui/button";
import { ApiError } from "@/lib/api-client";
import { Input } from "@/components/ui/input";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { ManifestView } from "./handover-manifest";

function toggle(values: string[], id: string, checked: boolean) {
  return checked ? [...new Set([...values, id])] : values.filter((v) => v !== id);
}

export function HandOver({ specialist }: { readonly specialist?: string }) {
  useUiTranslation();
  const access = useHandoverAccess();
  const [open, setOpen] = useState(false);
  if (!access.data?.can_transfer) return null;
  return <>
    <Button type="button" variant="outline" onClick={() => setOpen(true)}>
      <ArrowRightLeft aria-hidden className="mr-2 size-4" />{translateUi("Hand over")}
    </Button>
    {open && <HandoverDialog specialist={specialist} onClose={() => setOpen(false)} />}
  </>;
}

export function HandoverDialog({ specialist, automation, onClose }: {
  readonly automation?: string;
  readonly specialist?: string;
  readonly onClose: () => void;
}) {
  useUiTranslation();
  const { inventory, preview, offer } = useHandoverDialog();
  const form = useAppForm<Selection>({ defaultValues: {
    new_owner_user_id: "", specialists: specialist ? { [specialist]: true } : {},
    connections: [], automations: automation ? [automation] : [], exclude: [],
  } });
  const values = form.watch();
  const [review, setReview] = useState<{ manifest: HandoverManifest; request: string }>();
  const pending = preview.isPending || offer.isPending;
  const error = inventory.error ?? preview.error ?? offer.error;
  function prepare(input: Selection) {
    offer.reset();
    preview.mutate(input, {
      onSuccess: (manifest) => setReview({ manifest, request: crypto.randomUUID() }),
    });
  }
  function change(slot: string, checked: boolean) {
    const exclude = toggle(values.exclude, slot, !checked);
    form.setValue("exclude", exclude);
    prepare({ ...values, exclude });
  }
  function send() {
    if (!review || pending || review.manifest.blocked || preview.error) return;
    offer.mutate({ request_id: review.request, expected_version: review.manifest.version, preview_id: review.manifest.preview_id }, {
      onError: (cause) => {
        if (cause instanceof ApiError && cause.status === 409) setReview(undefined);
      },
      onSuccess: () => {
        toast.success(translateUi("Transfer requested. The recipient can accept it in Organizations."));
        onClose();
      },
    });
  }
  return <Dialog open onOpenChange={(open) => { if (!open && !pending) onClose(); }}>
    <DialogContent className="max-h-[90dvh] overflow-y-auto">
      <DialogHeader>
        <DialogTitle>{review ? translateUi("Review handover") : translateUi("Hand over")}</DialogTitle>
        <DialogDescription>{translateUi("The recipient accepts or declines all selected items together.")}</DialogDescription>
      </DialogHeader>
      {review ? <>
        <p className="break-all text-14">{translateUi("Destination")} · {values.new_owner_user_id}</p>
        <ManifestView manifest={review.manifest} onToggle={change} disabled={pending} />
      </> : <form id="handover" className="space-y-4 text-14" onSubmit={form.handleSubmit(prepare)}>
        <Label className="block space-y-1">
          {translateUi("Person or organization account ID")}
          <Input required disabled={pending} {...form.register("new_owner_user_id")} />
        </Label>
        {inventory.isLoading && <p>{translateUi("Loading…")}</p>}
        {(["specialist", "connection", "automation"] as const).map((kind) => <fieldset disabled={pending} key={kind} className="space-y-2">
          <Label asChild><legend>{kind === "specialist" ? translateUi("Specialists") : kind === "connection" ? translateUi("Additional connections") : translateUi("Additional automations")}</legend></Label>
          {inventory.data?.filter((item) => item.kind === kind).map(({ id, name }) => {
            const field = kind === "connection" ? "connections" : "automations";
            const selected = kind === "specialist" ? Object.hasOwn(values.specialists, id) : values[field].includes(id);
            return <div key={id}>
              <Label className="flex items-center gap-2 break-words">
                <input type="checkbox" checked={selected} onChange={(e) => {
                  form.setValue("exclude", []);
                  if (kind === "specialist") {
                    const next = { ...values.specialists };
                    if (e.target.checked) next[id] = true;
                    else delete next[id];
                    form.setValue("specialists", next);
                  } else form.setValue(field, toggle(values[field], id, e.target.checked));
                }} />
                <bdi>{name}</bdi>
              </Label>
              {selected && kind === "specialist" && <Label className="ml-5 flex items-center gap-2">
                <input type="checkbox" checked={values.specialists[id]}
                  onChange={(e) => form.setValue("specialists", { ...values.specialists, [id]: e.target.checked })} />
                {translateUi("Include specialist memory notes")}
              </Label>}
            </div>;
          })}
        </fieldset>)}
      </form>}
      {error && <p role="alert" className="text-14 text-destructive">{translateUi(error.message)}</p>}
      <DialogFooter>
        <Button variant="outline" disabled={pending} onClick={() => {
          if (review) { setReview(undefined); offer.reset(); preview.reset(); }
          else onClose();
        }}>{review ? translateUi("Back") : translateUi("Cancel")}</Button>
        {review ? <Button onClick={send} disabled={pending || review.manifest.blocked || !!preview.error}>
          {pending ? translateUi("Preparing…") : translateUi("Send handover")}
        </Button> : <Button type="submit" form="handover" disabled={pending || !Object.keys(values.specialists).length || !values.new_owner_user_id}>
          {translateUi("Review handover")}
        </Button>}
      </DialogFooter>
    </DialogContent>
  </Dialog>;
}
