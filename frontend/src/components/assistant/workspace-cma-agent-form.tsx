import { CmaConsentTerms } from "./cma-consent";
import { useEffect, type ReactNode } from "react";
import { useQuery } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { FieldHelp, Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Textarea } from "@/components/ui/textarea";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { CreationTerms, StepTitle } from "./workspace-cma-agent-terms";
import { creationKey, durationLabel, history, openJobs, options, request, notice, statusLabel, submission, textProblem, usePages, useRetryAfter, type useCreation } from "./workspace-cma-creation";
import { when } from "./workspace-cma-link";
import { usePlaces } from "./workspace-cma-places";
import { CreationProgress } from "./workspace-cma-progress";

type Creation = ReturnType<typeof useCreation>;

export function NewCmaAgent({ children, ...state }: Creation & { children: ReactNode }) {
  const { board, view, back, focus } = state;
  const active = focus ? { ...board, workspace: focus.workspace } : board;
  const existing = <section className="space-y-3 border-t border-line py-4">
    <h3 className="type-section-heading">{t("Use one I already have")}</h3>
    {children}
  </section>;
  if (view) return <CreationProgress fromList={!!focus} board={active} view={view} back={back} releaseReady={state.releaseReady} existing={existing} />;
  return <><Start {...state} />{existing}</>;
}

function OpenCreations({ board, show, focusJob }: Creation) {
  const list = useQuery({
    ...options, queryKey: [...creationKey(board), "open"],
    queryFn: ({ client, signal }) => request(client, board, "/jobs?open=true", openJobs, { signal }),
  });
  const limited = useRetryAfter(list.error);
  if (list.error) return <div role="alert">{notice(list.error)}
    <Button disabled={limited} onClick={() => void list.refetch()}>{t("Refresh")}</Button>
  </div>;
  if (!list.data) return <p role="status">{t("Loading…")}</p>;
  const { jobs, limit } = list.data;
  return <section className="space-y-2">
    <StepTitle>{t("Agent creations in progress")}</StepTitle>
    {jobs.length >= limit && <p role="alert">{t("You already have {{limit}} agent creations in progress. Wait for one to finish, or cancel one below.", { limit })}</p>}
    {jobs.map(j => <Button key={j.job} variant="secondary"
      className="flex w-full flex-wrap justify-between whitespace-normal text-left [overflow-wrap:anywhere]"
      onClick={() => { focusJob(j); show(j.job); }}>
      <span><bdi>{j.workspace_name}</bdi> · <bdi>{j.name}</bdi></span>
      <span>{statusLabel(j.status)} · {j.can_cancel ? t("View or cancel") : t("View")}</span>
    </Button>)}
    <Button disabled={list.isFetching} onClick={() => void list.refetch()}>{t("Refresh")}</Button>
  </section>;
}

function Start(state: Creation) {
  const { board, show, view, submit, conflict, releaseReady } = state;
  const jobs = usePages(board, "/jobs", history);
  const limited = useRetryAfter(jobs.error);
  const recent = jobs.data?.pages.flatMap(p => p.jobs);
  useEffect(() => {
    for (const page of jobs.data?.pages ?? [])
      for (const job of page.jobs) if (job.status === "ready") releaseReady(job.job);
  }, [jobs.data, releaseReady]);
  // A conflicting key names no job. Let the person choose instead of opening an unrelated request.
  const resume = !conflict && !state.atLimit && !submit.isPending && (view === undefined || submit.isError)
    && recent?.find((j, i) => j.status === "running" || j.status === "waiting" ||
      (i === 0 && j.check_first && j.job !== state.repeatedJob));
  useEffect(() => { if (resume) show(resume.job); }, [resume, show]);
  if (resume || (view === undefined && jobs.isPending)) return <p role="status">{t("Loading…")}</p>;
  return <>
    {state.atLimit && <OpenCreations {...state} />}
    <AgentForm {...state} />
    {jobs.error && <div role="alert">{notice(jobs.error)}
      <Button disabled={limited} onClick={() => void jobs.refetch()}>{t("Refresh")}</Button>
    </div>}
    {(!!recent?.length || conflict) && <section className="space-y-2">
      {conflict ? <StepTitle>{t("Recent requests")}</StepTitle> : <h3 className="type-assistant-row-title">{t("Recent requests")}</h3>}
      {!recent?.length && !jobs.error && <Button disabled={jobs.isFetching} onClick={() => void jobs.refetch()}>{t("Refresh")}</Button>}
      {recent?.map(j => <Button key={j.job} disabled={submit.isPending} variant="secondary"
        className="flex w-full flex-wrap justify-between whitespace-normal text-left [overflow-wrap:anywhere]"
        onClick={() => show(j.job)}>
        <bdi>{j.name}</bdi> <span>{statusLabel(j.status)} · {when(j.started_at)}</span>
      </Button>)}
      {jobs.hasNextPage && <Button disabled={limited || jobs.isFetching} onClick={() => void jobs.fetchNextPage()}>{t("Load more")}</Button>}
    </section>}
  </>;
}

function AgentForm({ board, form, target, select, submit, limited, atLimit }: Creation) {
  const { fields, choice, source, consent } = usePlaces(board, target, select);
  const { register, watch, handleSubmit } = form;
  const { name, system_prompt, preset, days } = watch();
  const nameError = textProblem(name.trim(), "name");
  const promptError = textProblem(system_prompt, "system_prompt");
  const valid = name.trim() && system_prompt.trim() && (preset === "guarded" || preset === "autonomous");
  const disabled = !valid || !!nameError || !!promptError || !choice || !source || submit.isPending || limited;
  return <form className="space-y-4 type-body [overflow-wrap:anywhere]" onSubmit={handleSubmit(values => {
    if (disabled) return;
    const body = submission.safeParse({ workspace: board.workspace, ...choice, payer: source.payer, connects: source.connects,
      name: values.name, system_prompt: values.system_prompt, preset: values.preset, duration_days: Number(values.days) });
    if (body.success) submit.mutate(body.data);
  })}>
    <StepTitle>{t("New CMA agent")}</StepTitle>
    <fieldset disabled={submit.isPending} className="min-w-0 space-y-4">
      <Label className="block space-y-1" data-label-size="assistant">
        <span>{t("Name")}</span>
        <Input {...register("name")} aria-invalid={!!nameError} required />
      </Label>
      {nameError && <p className="text-destructive" role="alert">{nameError}</p>}
      <Label className="block space-y-1" data-label-size="assistant">
        <span>{t("What should it do?")}</span>
        <Textarea {...register("system_prompt")} aria-invalid={!!promptError} required />
      </Label>
      {promptError && <p className="text-destructive" role="alert">{promptError}</p>}
      <fieldset className="min-w-0 space-y-2">
        <Label asChild><legend>{t("Rules")}</legend></Label>
        <Label className="flex items-start gap-2">
          <input type="radio" className="mt-1 accent-violet-deep" {...register("preset")} value="guarded" />
          <span>{t("Guarded · Starts read-only and asks before making changes.")}
            <FieldHelp className="block">{t("Answer in CMA while work shows as running here, or CMA stops it when the request times out.")}</FieldHelp>
          </span>
        </Label>
        <Label className="flex items-center gap-2">
          <input type="radio" className="accent-violet-deep" {...register("preset")} value="autonomous" />
          {t("Full access · Never asks.")}
        </Label>
      </fieldset>
      <Label className="block space-y-1" data-label-size="assistant">
        <span>{t("Permission lasts for")}</span>
        <NativeSelect {...register("days")}>
          {[1, 7, 14, 30].map(d => <option value={d} key={d}>{durationLabel(d)}</option>)}
        </NativeSelect>
      </Label>
      {fields}
    </fieldset>
    {source && <CreationTerms days={Number(days)} connects={source.connects} />}
    {consent && <CmaConsentTerms consent={consent} />}
    {submit.error && !atLimit && <p className="text-destructive" role="alert">{notice(submit.error)}</p>}
    <div className="flex justify-end">
      <Button type="submit" variant="primary" isLoading={submit.isPending} disabled={disabled}>
        {t("Create and link agent")}
      </Button>
    </div>
  </form>;
}
