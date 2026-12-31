import { cardText } from "@/lib/assistant/card-text";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { ExecutionPermissionCard } from "@/components/assistant/blocks/execution-permission-card";
import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { Bot, MessageSquare, RefreshCw, ShieldCheck } from "lucide-react";
import { toast } from "sonner";
import { ApprovalCard } from "@/components/assistant/blocks/approval-card";
import { BrandIcon } from "./brand-icon";
import { Skeleton } from "@/components/ui/skeleton";
import { WorkspaceReviews } from "./workspace-reviews";
import { StickyTitle } from "@/components/ui/compact-title";
import { cn } from "@/lib/utils";
import { AssistantButton } from "./ui/button";
import { AssistantTab, AssistantTabList, AssistantTabPanel, AssistantTabs } from "./ui/tab-switcher";
import { ASSISTANT_BOX, ASSISTANT_LIST, ASSISTANT_QUIET_BOX, ASSISTANT_ROW_PRESS } from "./ui/surfaces";
import { useDecideApproval, useServiceApprovalConfigs } from "@/hooks/use-approvals";
import { ApprovalRules } from "./approval-rules";
import { useAssistantApprovals, type ApprovalEntry } from "@/hooks/use-assistant-workspace";
import { ApiError } from "@/lib/api-client";
import type { AssistantApprovalEntry } from "@/lib/assistant/approvals";
import type { ApprovalDecision, ApprovalDecisionChannel } from "@/types/assistant";

function channelLabel(channel: ApprovalDecisionChannel | null): string {
  return channel === "web"
    ? "Web"
    : channel === "telegram"
      ? "Telegram"
      : channel === "mobile"
        ? "Mobile"
        : "";
}

function timestamp(value: string | null | undefined): number | null {
  const parsed = value ? Date.parse(value) : NaN;
  return Number.isFinite(parsed) ? parsed : null;
}

/** Missing and malformed timestamps always follow dated entries. */
function compareIsoDates(
  left: string | null | undefined,
  right: string | null | undefined,
  direction: "ascending" | "descending",
) {
  const a = timestamp(left),
    b = timestamp(right);
  if (a === null) return b === null ? 0 : 1;
  if (b === null) return -1;
  return direction === "ascending" ? a - b : b - a;
}

function dayLabel(value: string | null | undefined) {
  const time = timestamp(value);
  if (time === null) return "Unknown date";
  const date = new Date(time);
  const today = new Date();
  const yesterday = new Date(today);
  yesterday.setDate(today.getDate() - 1);
  if (date.toDateString() === today.toDateString()) return "Today";
  if (date.toDateString() === yesterday.toDateString()) return "Yesterday";
  return date.toLocaleDateString(getFormattingLocale(), {
    year: "numeric",
    month: "short",
    day: "numeric",
  });
}

/** Under this much time left, the countdown turns from amber to red. */
const URGENT_MS = 5 * 60_000;

/** "14 min left", "2 h left", "3 days left", or "Time's up" for the inbox list. */
function timeLeft(expiresAt: string, now: number): string {
  const ms = Date.parse(expiresAt) - now;
  if (Number.isNaN(ms)) return "";
  if (ms <= 0) return translateUi("Time's up");
  const minutes = Math.ceil(ms / 60_000);
  if (minutes < 60) return translateUi("{{count}} min left", { count: minutes });
  const hours = Math.round(minutes / 60);
  if (hours < 48) return translateUi("{{count}} h left", { count: hours });
  return translateUi("{{count}} days left", { count: Math.round(hours / 24) });
}

/** Up to two initials from a requester label such as "claude-code-agent" → "CC". */
function initials(label: string): string {
  const words = label.split(/[^\p{L}\p{N}]+/u).filter(Boolean);
  const letters = (words.length > 1 ? [words[0]!, words[1]!] : [words[0] ?? ""]).map((word) => [...word][0] ?? "");
  return letters.join("").toUpperCase() || "?";
}

/** The requester's own label; null when the server sent none. */
function requesterOf(entry: ApprovalEntry): string | null {
  return entry.requesterLabel?.trim() || null;
}

function titleOf(entry: ApprovalEntry) {
  if (!("reviewPath" in entry)) return entry.block.body;
  return entry.lines?.length ? cardText(entry.lines, translateUi) : translateUi(entry.block.body);
}

const OUTCOME: Record<ApprovalDecision, { label: string; className: string }> = {
  approved: { label: "Approved", className: "bg-done-soft text-done" },
  denied: { label: "Denied", className: "bg-stop-soft text-stop" },
  expired: { label: "Expired", className: "bg-overlay-strong text-muted-foreground" },
  cancelled: { label: "Cancelled", className: "bg-overlay-strong text-muted-foreground" },
};

function EmptyState({ history = false }: { readonly history?: boolean }) {
  useUiTranslation();
  return (
    <div className="rounded-[18px] border border-dashed border-line-strong px-7 py-9 text-center">
      {history ? null : <ShieldCheck aria-hidden className="mx-auto mb-2 size-7 text-done" />}
      <p className="type-subheading text-foreground">
        {history ? translateUi("No decisions yet") : translateUi("Nothing waiting on you")}
      </p>
      <p className="mt-1 text-15 text-muted-foreground">
        {history
          ? translateUi("Recent service approvals and chat actions you decide on or let expire appear here.")
          : translateUi("You have no pending service approvals or chat actions to review.")}
      </p>
    </div>
  );
}

function HistorySection({
  entries,
}: {
  readonly entries: readonly ApprovalEntry[];
}) {
  useUiTranslation();
  const idPrefix = useId();
  const proposals: AssistantApprovalEntry[] = [];
  const days = new Map<string, ApprovalEntry[]>();
  for (const entry of entries) {
    if (!("reviewPath" in entry) && entry.block.execution_proposal && entry.block.decision_destination !== "originating_owner_chat") {
      proposals.push(entry);
      continue;
    }
    const day = dayLabel(entry.decidedAt ?? entry.requestedAt);
    days.set(day, [...(days.get(day) ?? []), entry]);
  }
  return (
    <div className="space-y-[18px]">
      {proposals.length ? (
        <div className="space-y-3">
          {proposals.map((entry) => (
            <ExecutionPermissionCard
              key={entry.requestId}
              requestId={entry.requestId}
              proposal={entry.block.execution_proposal!}
              variant="page"
            />
          ))}
        </div>
      ) : null}
      {[...days].map(([day, rows], index) => {
        const headingId = `${idPrefix}-day-${index}`;
        return (
          <section key={day} aria-labelledby={headingId}>
            <h3 id={headingId} className="mb-2 type-secondary-emphasis text-faint">{day}</h3>
            <ul className={ASSISTANT_LIST}>
              {rows.map((entry) => {
                const decision = entry.block.decision;
                const outcome = decision ? OUTCOME[decision] : null;
                const at = timestamp(entry.decidedAt ?? entry.requestedAt);
                return (
                  <li key={entry.requestId} className="flex items-center gap-3 px-4 py-3">
                    {"reviewPath" in entry
                      ? <MessageSquare aria-hidden className="size-5 shrink-0 text-faint" />
                      : <BrandIcon slug={`api-${entry.block.service_slug}`} size="sm" />}
                    <div className="min-w-0 flex-1">
                      <p className="line-clamp-2 break-words text-15 text-foreground" title={titleOf(entry)}>
                        {titleOf(entry)}
                      </p>
                      <p className="break-words type-secondary text-faint">
                        {[
                          ...("reviewPath" in entry ? [entry.requesterLabel] : [
                            requesterOf(entry) ?? entry.block.agent_key_prefix,
                            entry.serviceName,
                            channelLabel(entry.block.decision_channel),
                          ]),
                          at === null
                            ? ""
                            : new Date(at).toLocaleTimeString(getFormattingLocale(), {
                                hour: "numeric",
                                minute: "2-digit",
                              }),
                        ]
                          .filter(Boolean)
                          .join(" · ")}
                        {!("reviewPath" in entry) && decision === "expired" && entry.block.approval_mode === "per_request" && (
                          <span> · {translateUi("Nothing was sent.")}</span>
                        )}
                      </p>
                      {"reviewPath" in entry && (
                        <a className="type-secondary-emphasis text-violet-deep underline underline-offset-4" href={entry.reviewPath}>
                          {translateUi("Open in chat")}
                        </a>
                      )}
                    </div>
                    <span className={cn("shrink-0 whitespace-nowrap rounded-full px-2.5 py-[3px] type-secondary-emphasis", outcome?.className ?? "bg-overlay-strong text-muted-foreground")}>
                      {outcome ? translateUi(outcome.label) : translateUi("Pending")}
                    </span>
                  </li>
                );
              })}
            </ul>
          </section>
        );
      })}
    </div>
  );
}

/**
 * Everything waiting, most urgent first. A listbox: arrow keys move the
 * choice, and the chosen request opens in the card beside it.
 */
function WaitingList({
  entries,
  selectedId,
  onSelect,
}: {
  readonly entries: readonly ApprovalEntry[];
  readonly selectedId: string;
  readonly onSelect: (requestId: string) => void;
}) {
  useUiTranslation();
  const [now, setNow] = useState(() => Date.now());
  const listRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(timer);
  }, []);

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    const keys: Record<string, (index: number) => number> = {
      ArrowDown: (index) => Math.min(entries.length - 1, index + 1),
      ArrowUp: (index) => Math.max(0, index - 1),
      Home: () => 0,
      End: () => entries.length - 1,
    };
    const move = keys[event.key];
    if (!move) return;
    event.preventDefault();
    const index = entries.findIndex((entry) => entry.requestId === selectedId);
    const next = entries[move(Math.max(0, index))];
    if (!next) return;
    onSelect(next.requestId);
    listRef.current
      ?.querySelector<HTMLElement>(`[data-request-id="${CSS.escape(next.requestId)}"]`)
      ?.focus();
  }

  return (
    <div
      ref={listRef}
      role="listbox"
      aria-label={translateUi("Waiting for you")}
      onKeyDown={onKeyDown}
      className={cn(ASSISTANT_LIST, "rounded-2xl @min-[700px]:sticky @min-[700px]:top-5 @min-[700px]:max-h-[calc(100vh-140px)] @min-[700px]:overflow-y-auto")}
    >
      {entries.map((entry) => {
        const selected = entry.requestId === selectedId;
        const left = timeLeft(entry.block.expires_at, now);
        const urgent = Date.parse(entry.block.expires_at) - now < URGENT_MS;
        const requester = requesterOf(entry);
        return (
          <button
            key={entry.requestId}
            type="button"
            role="option"
            aria-selected={selected}
            tabIndex={selected ? 0 : -1}
            data-request-id={entry.requestId}
            onClick={() => onSelect(entry.requestId)}
            className={cn(
              "assistant-ui flex w-full cursor-pointer items-start gap-2.5 px-4 py-3 text-left hover:bg-overlay",
              ASSISTANT_ROW_PRESS,
              selected && "bg-overlay-strong shadow-[inset_3px_0_0_var(--color-violet-deep)] hover:bg-overlay-strong",
            )}
          >
            <span aria-hidden="true" className="grid size-[26px] shrink-0 place-items-center rounded-full bg-lilac-soft type-avatar-initials text-violet-deep">
              {requester ? initials(requester) : <Bot className="size-3.5" />}
            </span>
            <span className="min-w-0 flex-1">
              <span className="line-clamp-2 break-words type-body text-foreground" title={titleOf(entry)}>
                {titleOf(entry)}
              </span>
              {left ? (
                <span className={cn("mt-[3px] flex items-center gap-1.5 whitespace-nowrap tabular-nums type-secondary-emphasis", urgent ? "text-stop" : "text-ask")}>
                  <span aria-hidden="true" className={cn("size-[7px] shrink-0 rounded-full", urgent ? "bg-stop" : "bg-ask-dot")} />
                  {left}
                </span>
              ) : null}
            </span>
          </button>
        );
      })}
    </div>
  );
}

export function ApprovalsView() {
  useUiTranslation();
  const approvals = useAssistantApprovals();
  const protections = useServiceApprovalConfigs();
  const [chosenTab, setTab] = useState<string | null>(null);
  // With nothing waiting and nothing set up, the useful place to land is Rules.
  // Decided once per visit, so saving the first protection does not move the tab.
  const [landingTab, setLandingTab] = useState<string | null>(null);
  if (landingTab === null && !approvals.isLoading && !approvals.isError && protections.data) {
    setLandingTab(
      approvals.pending.length === 0 && !approvals.waitingCards.more && protections.data.configs?.length === 0
        ? "rules"
        : "pending",
    );
  }
  const tab = chosenTab ?? landingTab ?? "pending";
  const [chosenId, setChosenId] = useState<string | null>(null);
  const cardRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!approvals.isError) return;
    toast.error(translateErrorMessage("Could not load approvals"), {
      id: "assistant-approvals-load-failed",
    });
  }, [approvals.isError]);
  const decide = useDecideApproval();
  const pending = [...approvals.pending].sort((a, b) =>
    compareIsoDates(a.block.expires_at, b.block.expires_at, "ascending"),
  );
  const decided = [...approvals.history].sort((a, b) =>
    compareIsoDates(
      a.decidedAt ?? a.requestedAt,
      b.decidedAt ?? b.requestedAt,
      "descending",
    ),
  );
  // A decided or expired choice leaves the list; the most urgent one takes its place.
  const chosen = pending.find((entry) => entry.requestId === chosenId) ?? pending[0];

  function choose(requestId: string) {
    setChosenId(requestId);
    // In a narrow column the card sits above the list; bring it into view.
    const reduced = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
    cardRef.current?.scrollIntoView?.({ block: "nearest", behavior: reduced ? "auto" : "smooth" });
  }

  async function handleDecide(
    entry: AssistantApprovalEntry,
    approved: boolean,
  ): Promise<void> {
    try {
      await decide.mutateAsync({ requestId: entry.requestId, approved });
      toast.success(translateUi(approved ? "Request approved" : "Request denied"));
    } catch (error) {
      toast.error(
        translateErrorMessage(error instanceof ApiError
          ? error.message
          : approved ? "Failed to approve the request" : "Failed to deny the request"),
      );
    }
  }

  return (
    <div className="w-full sm:pt-2.5">
      <StickyTitle title={translateUi("Approvals")}>
        <header className="mb-8">
          <div className="mb-3 flex items-center gap-2.5 type-assistant-eyebrow text-faint after:h-px after:w-7 after:bg-line-strong">
            {translateUi("Workspace · Approvals")}
          </div>
          <h1 className="type-assistant-headline text-foreground">
            {translateUi("Review")} <em>{translateUi("requests")}</em>
          </h1>
          <p className="mt-3 max-w-[58ch] type-assistant-intro text-muted-foreground">
            {translateUi("Review service requests here. Open chat actions in their original conversation to allow or deny them.")}
          </p>
        </header>
      </StickyTitle>
      <WorkspaceReviews />
      <AssistantTabs value={tab} onValueChange={setTab}>
        <AssistantTabList aria-label={translateUi("Approval status")} className="mb-6">
          <AssistantTab value="pending">
            {translateUi("Waiting")} {(!approvals.isError || pending.length > 0) && !approvals.isLoading && (
              <span className="tabular-nums">({pending.length.toLocaleString(getFormattingLocale())}{approvals.waitingCards.more ? "+" : ""})</span>
            )}
          </AssistantTab>
          <AssistantTab value="history">{translateUi("History")}</AssistantTab>
          <AssistantTab value="rules">{translateUi("Rules")}</AssistantTab>
        </AssistantTabList>
        <AssistantTabPanel value="rules"><ApprovalRules /></AssistantTabPanel>
        {tab === "rules" ? null : approvals.isError ? (
          <div className={cn(ASSISTANT_QUIET_BOX, "mb-6 flex flex-wrap items-center gap-3")}>
            <span className="min-w-0 flex-1">{translateUi("Approvals may be out of date until the backend responds.")}</span>
            <AssistantButton variant="quiet" onClick={approvals.refetch}>
              <RefreshCw aria-hidden />{translateUi("Retry")}</AssistantButton>
          </div>
        ) : null}
        {tab === "rules" ? null : approvals.isLoading ? (
          <div
            role="status"
            aria-label={translateUi("Loading approvals")}
            className="space-y-3"
          >
            {Array.from({ length: 3 }, (_, i) => (
              <Skeleton key={i} className="h-24 w-full rounded-[18px]" />
            ))}
          </div>
        ) : (
          <>
            <AssistantTabPanel value="pending">
              {chosen ? (
                <div className="@container">
                  <div className="grid grid-cols-[minmax(0,1fr)] items-start gap-5 @min-[700px]:grid-cols-[min(340px,38%)_minmax(0,1fr)]">
                    <WaitingList entries={pending} selectedId={chosen.requestId} onSelect={choose} />
                    <div ref={cardRef} className="-order-1 min-w-0 scroll-mt-5 @min-[700px]:order-none">
                      {"reviewPath" in chosen ? (
                        <article key={chosen.requestId} className={cn(ASSISTANT_BOX, "rounded-[22px] p-5")}>
                          <p className="break-words type-secondary text-faint">
                            {chosen.requesterLabel} · <time dateTime={chosen.requestedAt}>{new Date(chosen.requestedAt).toLocaleString(getFormattingLocale())}</time>
                          </p>
                          <h3 className="mt-4 whitespace-pre-wrap break-words type-assistant-request-title text-foreground">{titleOf(chosen)}</h3>
                          <AssistantButton asChild className="mt-5">
                            <a href={chosen.reviewPath}><MessageSquare aria-hidden />{translateUi("Open in chat")}</a>
                          </AssistantButton>
                        </article>
                      ) : <article
                        key={chosen.requestId}
                        aria-label={translateUi("{{value1}} request", { value1: chosen.serviceName })}
                      >
                        <ApprovalCard
                          variant="page"
                          block={chosen.block}
                          serviceName={chosen.serviceName}
                          requester={chosen.requesterLabel}
                          kind={chosen.kind}
                          onDecide={(approved) => handleDecide(chosen, approved)}
                        />
                      </article>}
                    </div>
                  </div>
                </div>
              ) : approvals.isError || approvals.waitingCards.more ? null : (
                <EmptyState />
              )}
              {approvals.waitingCards.more && (
                <AssistantButton className="mt-4" variant="quiet" disabled={approvals.waitingCards.fetching} onClick={approvals.waitingCards.more}>
                  {translateUi("Show more chat actions")}
                </AssistantButton>
              )}
            </AssistantTabPanel>
            <AssistantTabPanel value="history">
              {decided.length ? <HistorySection entries={decided} /> : approvals.isError || approvals.historyCards.more ? null : <EmptyState history />}
              {approvals.historyCards.more && (
                <AssistantButton className="mt-4" variant="quiet" disabled={approvals.historyCards.fetching} onClick={approvals.historyCards.more}>
                  {translateUi("Show more chat actions")}
                </AssistantButton>
              )}
            </AssistantTabPanel>
          </>
        )}
      </AssistantTabs>
    </div>
  );
}
