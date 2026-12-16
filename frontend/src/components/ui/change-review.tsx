import { getFormattingLocale } from "@/lib/formatting-locale";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { flushSync } from "react-dom";
import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { toast } from "sonner";
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogDescription, DialogBody, DialogFooter } from "./dialog";
import { Button } from "./button";
import { GroupedList, GroupedRow } from "./grouped-list";
import { afterGroupedFormCommit, type GroupedFormEntry } from "@/lib/grouped-form";
import type { FormChange } from "@/lib/grouped-form-changes";
import { DrawerSectionInfoContext } from "@/lib/drawer-section-info";

function ReviewLine({ children, fullText }: { readonly children: ReactNode; readonly fullText: string }) {
  useUiTranslation();
  const [expanded, setExpanded] = useState(false);
  const [overflow, setOverflow] = useState(false);
  const value = useRef<HTMLParagraphElement>(null);
  useLayoutEffect(() => {
    const node = value.current;
    if (!node || expanded) return;
    const measure = () => setOverflow(node.scrollWidth > node.clientWidth);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => observer.disconnect();
  }, [fullText, expanded]);
  return <div className="flex min-w-0 items-start gap-2">
    <p ref={value} data-review-line="" title={fullText} className={`min-w-0 flex-1 type-secondary ${expanded ? "break-words whitespace-pre-wrap" : "truncate"}`}>{children}</p>
    {overflow && <button type="button" className="shrink-0 type-row-title text-primary-text" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>{expanded ? translateUi("Show less") : translateUi("Show more")}</button>}
  </div>;
}
function Change({ change }: { readonly change: FormChange }) {
  useUiTranslation();
  const label = <span className="font-medium text-foreground">{change.label}: </span>;
  return <GroupedRow className="items-start">
    <div className="min-w-0 flex-1 space-y-1">
      {change.added ? <>
        {change.added.map((value) => <ReviewLine key={`+${value}`} fullText={`${change.label}: + ${value}`}>{label}<span className="text-foreground">+ {value}</span></ReviewLine>)}
        {change.removed.map((value) => <ReviewLine key={`-${value}`} fullText={`${change.label}: − ${value}`}>{label}<span className="text-text-tertiary">− {value}</span></ReviewLine>)}
      </> : <ReviewLine fullText={`${change.label}: ${change.before} → ${change.after}`}>
        {label}<span data-review-value="before" className="text-text-tertiary line-through">{change.before}</span><span className="text-text-tertiary"> → </span><span data-review-value="after" className="text-foreground">{change.after}</span>
      </ReviewLine>}
    </div>
  </GroupedRow>;
}

/** Reads registrations again after the save commit, so partial successes name only cleared drafts. */
export function ChangeReview({ entries, save, disabled, children }: {
  readonly entries: readonly GroupedFormEntry[];
  readonly save: () => Promise<void | readonly string[]>;
  readonly disabled?: boolean;
  readonly children: (review: () => void) => ReactNode;
}) {
  useUiTranslation();
  const [review, setReview] = useState<{ id?: string; label: string; changes: readonly FormChange[] }[] | null>(null);
  const [saving, setSaving] = useState(false);
  const latest = useRef(entries);
  useLayoutEffect(() => { latest.current = entries; });
  return <>
    {children(() => { const dirty = entries.filter((entry) => entry.dirty); if (dirty.length && !saving && !disabled) setReview(dirty.map((entry) => ({ id: entry.id, label: entry.label, changes: entry.changes?.() ?? [] }))); })}
    <Dialog open={review !== null} onOpenChange={(open) => { if (!open && !saving) setReview(null); }}>
      <DialogContent scrollMode="body" className="bg-background">
        <DialogHeader><DialogTitle>{translateUi("Review changes")}</DialogTitle><DialogDescription>{translateUi("Check what will be saved before continuing.")}</DialogDescription></DialogHeader>
        <DialogBody className="space-y-6 py-4"><DrawerSectionInfoContext value={false}>
          {review?.map((section, index) => {
            const current = section.id ? entries.find((entry) => entry.id === section.id) : entries.length === 1 ? entries[0] : undefined;
            const title = current?.label ?? section.label;
            return (
              <GroupedList key={section.id ?? index} title={title.charAt(0).toLocaleUpperCase() + title.slice(1)}>
                {section.changes.length ? section.changes.map((change, index) => <Change key={index} change={change} />) : <GroupedRow title={translateUi("Save changes to this section")} />}
              </GroupedList>
            );
          })}
        </DrawerSectionInfoContext></DialogBody>
        <DialogFooter className="border-t border-border/50 bg-background">
          <Button type="button" variant="ghost" disabled={saving} onClick={() => setReview(null)}>{translateUi("Keep editing")}</Button>
          <Button type="button" variant="primary" disabled={saving || disabled} onClick={async () => {
            const attempted = entries.filter((entry) => entry.dirty);
            const formatList = (labels: readonly string[]) =>
              new Intl.ListFormat(getFormattingLocale(), { style: "long", type: "conjunction" }).format(labels);
            const stillDirty = (entry: GroupedFormEntry) => {
              const current = entry.id
                ? latest.current.find((item) => item.id === entry.id)
                : latest.current.find((item) => item.label === entry.label);
              return Boolean(current && (current.isDirty?.() ?? current.dirty));
            };
            setSaving(true);
            try {
              const result = await save();
              flushSync(() => {});
              await afterGroupedFormCommit();
              const saved = [...new Set(result ?? attempted.filter((entry) => entry.changes ? entry.changes().length === 0 : !latest.current.some((current) => current.label === entry.label && current.dirty)).map((entry) => entry.label))];
              const failed = [...new Set(attempted.filter((entry) => !saved.includes(entry.label) && stillDirty(entry)).map((entry) => entry.label))];
              if (saved.length) toast.success(translateUi("Saved {{value1}}", { value1: formatList(saved) }));
              if (failed.length) toast.error(translateUi("Could not save {{value1}}", { value1: formatList(failed) }));
            } catch {
              const failed = [...new Set(attempted.map((entry) => entry.label))];
              if (failed.length) toast.error(translateUi("Could not save {{value1}}", { value1: formatList(failed) }));
            }
            finally { setReview(null); setSaving(false); }
          }}>{saving ? translateUi("Saving…") : translateUi("Save changes")}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  </>;
}
