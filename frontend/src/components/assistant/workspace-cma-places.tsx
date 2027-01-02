import { useEffect, type Dispatch, type SetStateAction } from "react";
import { useQuery } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { FieldHelp, Label } from "@/components/ui/label";
import type { Board } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { catalog, creationKey, notice, options, places, reason, request, usePages, useRetryAfter, type Target } from "./workspace-cma-creation";

export function usePlaces(board: Board, target: Target, select: Dispatch<SetStateAction<Target>>) {
  const list = usePages(board, "", catalog);
  const page = list.data?.pages.at(-1);
  const boxes = list.data?.pages.flatMap(p => p.sandboxes) ?? [];
  const current = typeof target === "object" ? target : undefined;
  const sandbox = boxes.find(box => box.id === current?.sandbox)?.id;
  const inside = useQuery({
    ...options, enabled: !!sandbox, queryKey: [...creationKey(board), "places", sandbox],
    queryFn: async ({ client, signal }) => {
      const params = new URLSearchParams({ workspace: board.workspace, sandbox: sandbox! });
      const data = await request(client, board, "/places?" + params, places, { signal });
      if (data.choices.some(c => c.parent.sandbox_id !== sandbox)) throw new Error("412");
      return data;
    },
  });
  const rows = inside.data?.choices;
  // Pin even the sole place by ID. A refresh must never move the agent.
  useEffect(() => {
    const only = rows?.length === 1 && rows[0];
    if (current && !current.place && only && only.review && !only.blocked_by.length)
      select(prev => prev === current ? { ...current, place: only.parent.workspace_id } : prev);
  }, [rows, current, select]);

  const fresh = page?.choices[0];
  const taken = page && page.slot.used >= page.slot.limit;
  const quota = page?.quota;
  const block = fresh?.blocked_by[0];
  const available = !taken && quota?.free !== 0 && !block && !!fresh?.review;
  const picked = target === "new" ? available && fresh : rows?.find(c => c.parent.workspace_id === current?.place);
  const source = current ? inside.data : page;
  const error = list.error ?? inside.error;
  const busy = useRetryAfter(error) || list.isFetching || inside.isFetching;
  const choice = !error && !busy && picked && !picked.blocked_by.length && picked.review
    ? { parent: picked.parent, review: picked.review, consent_review: picked.consent?.review } : undefined;
  const problem = (code?: string) => reason(code ?? "cma_parent_unavailable") ?? t("This place is unavailable. Choose another place.");
  const fields = <fieldset className="min-w-0 space-y-2">
    <Label asChild><legend>{t("Where should it work?")}</legend></Label>
    {page && <>
      <div className="space-y-1 type-secondary text-muted-foreground">
        <p>{quota ? t("You use {{used}} of {{limit}} CMA Sandboxes. Paused ones count too.", quota)
          : reason("cma_quota_unavailable")}</p>
        {taken && <p>{reason(block ?? "cma_sandbox_account_slot_occupied")}</p>}
        {quota?.free === 0 && <p>{reason("sandbox_limit_reached")}</p>}
        {!available && !taken && quota?.free !== 0 && <p>{t("New Sandboxes aren’t available here.")}</p>}
        {quota?.free === 0 && <p>{t("Choose an existing Sandbox or manage your Sandboxes in CMA.")}</p>}
        <a className="inline-block text-violet-deep underline" href={page.manage_url} target="_blank" rel="noreferrer">
          {t("Manage Sandboxes in CMA")}
        </a>
      </div>
      {(available || target === "new") && <Label className="flex min-h-7 items-center gap-2">
        <input type="radio" className="accent-violet-deep" name="sandbox" disabled={!available}
          checked={target === "new"} onChange={() => select("new")} />
        {t("New Sandbox")}
      </Label>}
      {boxes.length > 0 && <>
        <p className="type-body-strong">{t("In an existing Sandbox")}</p>
        <p className="type-secondary text-muted-foreground">{t("Agents in the same Sandbox share its files.")}</p>
      </>}
      {boxes.map((box, i) => <div key={box.id}>
        <Label className="flex min-h-7 items-center gap-2">
          <input className="shrink-0 accent-violet-deep" type="radio" name="sandbox" checked={sandbox === box.id}
            onChange={() => select({ sandbox: box.id })} />
          <bdi>{box.name || t("Sandbox {{number}}", { number: i + 1 })}</bdi>
          {["paused", "suspended"].includes(box.status) && <FieldHelp className="text-ask">
            {t("Paused · Can start again")}
          </FieldHelp>}
        </Label>
        {sandbox === box.id && rows && <div className="ml-6 space-y-1">
          {(rows.length === 0 || (current?.place && !picked)) && <p role="alert">{problem()}</p>}
          {rows.map(c => {
            const disabled = !!c.blocked_by.length || !c.review;
            const place = c.parent.workspace_id;
            if (rows.length === 1 && (!current?.place || picked))
              return disabled && <p key={place} role="alert">{problem(c.blocked_by[0])}</p>;
            return <Label key={place} className="flex min-h-7 items-center gap-2">
              <input type="radio" className="accent-violet-deep" name="place" checked={current?.place === place}
                disabled={disabled} onChange={() => select({ sandbox, place })} />
              <bdi>{c.label}</bdi>{disabled && <FieldHelp>{problem(c.blocked_by[0])}</FieldHelp>}
            </Label>;
          })}
        </div>}
      </div>)}
      {current && !sandbox && !busy && <p role="alert">{problem()}</p>}
      {list.hasNextPage && <Button type="button" size="sm" disabled={busy}
        onClick={() => void list.fetchNextPage()}>{t("More Sandboxes")}</Button>}
    </>}
    {busy && <p role="status">{t("Loading…")}</p>}
    {error && <div role="alert"><p>{notice(error)}</p>
      <Button type="button" disabled={busy} onClick={() => void (list.error ? list : inside).refetch()}>{t("Refresh")}</Button>
    </div>}
  </fieldset>;
  return { fields, choice, source, consent: picked ? picked.consent : undefined };
}
