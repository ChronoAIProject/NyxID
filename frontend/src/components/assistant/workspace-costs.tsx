import { useLayoutEffect, type Dispatch, type SetStateAction } from "react";
import { Link } from "@tanstack/react-router";
import { useBillingWallet } from "@/hooks/use-billing";
import { useBillingBenefits } from "@/hooks/use-billing-benefits";
import { useOrgs } from "@/hooks/use-orgs";
import { useWorkspaceRead, type Board } from "@/hooks/use-assistant-workspaces";
import { unlimitedStarts } from "@/hooks/use-workspace-starts";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { exactCredits, parseCredits } from "@/lib/credits";
import { workspace, type Actor, type Department, type Item } from "@/schemas/assistant_workspaces";
import { period, type Meter } from "@/schemas/workspace-activity";
import type { Proposal } from "@/schemas/workspace-setup";
import { useAuthStore } from "@/stores/auth-store";
import { isBillingAvailable } from "@/types/api";
import { spend } from "./workspace-activity/format";

type Workspace = ReturnType<typeof workspace.parse>;
// Guild WorkspaceLimits::DEFAULTS, in millionths. Before creation there is
// no workspace to query. Guild can also stop work earlier at deployment limits.
const day = 86_400;
const defaultGoal = "20000000";
const defaultPeriod = "100000000";

// Each open review can have independent first reads (e.g. two payers).
// A failed read shows a warning and leaves the decision with the person.
type Checks = Dispatch<SetStateAction<number>>;
function Checking({ checks }: { checks: Checks }) {
  useLayoutEffect(() => {
    checks(n => n + 1);
    return () => checks(n => n - 1);
  }, [checks]);
  return <p>{t("Loading…")}</p>;
}

function Funding({ organization, checks }: { organization?: string; checks: Checks }) {
  const wallet = useBillingWallet(organization);
  const benefits = useBillingBenefits(1, organization);
  const account = wallet.data;
  const available = account && exactCredits(account.available, account.available_credits, "whole");
  const free = benefits.data?.summary.unreserved;
  const billing = <Link to="/assistant" target="_blank" rel="noopener" className="type-action-link text-violet-deep underline"
    search={{ panel: "billing", panelOwnerId: organization }}>{t("Billing")}</Link>;
  if (wallet.isLoading || benefits.isLoading) return <Checking checks={checks} />;
  if (account?.suspended || account?.collection_state === "suspended" ||
    (organization && wallet.isSuccess && !account?.lago_subscription_id)) {
    return <p className="text-ask">{t("Billing needs attention before paid work can start.")} {billing}</p>;
  }
  if (wallet.isError || benefits.isError || available == null || free == null) {
    return <p>{t("Couldn’t check available credits.")} {billing}</p>;
  }
  if (parseCredits(free) > 0n) return <p>{organization
    ? t("The organization has free credits. Eligible work uses them before paid credits.")
    : t("You have free credits. Eligible work uses them before paid credits.")}</p>;
  if (parseCredits(available) > 0n) return <p>{organization
    ? t("Paid work uses the organization’s credits.")
    : t("Paid work uses your credits.")}</p>;
  if (account?.has_payment_instrument && account.plan_kind !== "prepaid" &&
      parseCredits(exactCredits(account.available_with_overdraft, account.available_with_overdraft_credits, "whole")!) > 0n) {
    return <p className="text-ask">{t("No credits are available. Eligible work can use the payment method on file.")} {billing}</p>;
  }
  return <p className="text-ask">{organization
    ? t("The organization has no credits. Work that needs credits will wait.")
    : t("You have no credits. Work that needs credits will wait.")} {billing}</p>;
}

function OrganizationFunding({ id, checks }: { id: string; checks: Checks }) {
  const orgs = useOrgs();
  if (orgs.isLoading) return <Checking checks={checks} />;
  return orgs.isSuccess && orgs.data.some(org => org.id === id && ["admin", "owner"].includes(org.your_role))
    ? <Funding organization={id} checks={checks} /> : null;
}

function lowest(first: string, ...values: (string | null | undefined)[]) {
  return values.reduce<string>((min, n) => n != null && BigInt(n) < BigInt(min) ? n : min, first);
}

function Limits({ place, meters, department, item, setup }: {
  setup?: Proposal["spend_limits"];
  place?: Workspace; meters?: Meter[]; department?: Department; item?: Item;
}) {
  const unit = place ? place.spend_unit : "credit";
  const seconds = place?.limits?.period_seconds ?? day;
  const goal = lowest(place?.limits?.goal ?? setup?.goal ?? defaultGoal, department?.limits?.goal, item?.limits?.goal);
  const spending = meters?.filter(m => m.metric === "spend") ?? [];
  const rolling = lowest(place?.limits?.period ?? setup?.period ?? defaultPeriod,
    spending.find(m => !m.department && !m.daily && m.seconds === seconds)?.limit);
  const local = lowest(rolling, department?.limits?.period, item?.limits?.period,
    spending.find(m => m.department && !m.daily && m.seconds === seconds)?.limit);
  const deployment = spending.find(m => m.daily)?.limit;
  const daily = seconds === day ? lowest(rolling, deployment) : deployment;
  return <>
    <p className="type-secondary-emphasis">{daily != null
      ? t("About {{goal}} per goal and {{daily}} per day across the workspace.", { goal: spend(goal, unit), daily: spend(daily, unit) })
      : t("About {{goal}} per goal. The daily limit is unavailable.", { goal: spend(goal, unit) })}</p>
    {seconds !== day && <p>{t("About {{limit}} in any {{seconds}} seconds.", { limit: spend(rolling, unit), seconds })}</p>}
    {local !== rolling && <p>{t("This assignment also has a limit of about {{limit}} in {{seconds}} seconds.", { limit: spend(local, unit), seconds })}</p>}
    <p>{t("These limits pause new starts. Costs reported later can take the total higher.")}</p>
  </>;
}

export function SetupCosts({ card, owner, checks }: { card: Proposal; owner: string; checks: Checks }) {
  const billing = useAuthStore(s => isBillingAvailable(s.user));
  const connected = card.agents.some(a => !a.open && a.kind === "connected");
  const payers = new Set(card.agents.filter(a => a.kind !== "connected").map(a => a.payer));
  const org = card.plan.organization_id;
  return <div className="mb-4 space-y-1 type-secondary text-text-secondary" role="status">
    <p>{card.daily_starts && card.daily_starts >= unlimitedStarts ? `${t("Daily limit")} · ${t("No limit")}` : t("{{count}} starts in 24 hours", { count: card.daily_starts })}</p>
    <Limits setup={card.spend_limits} />
    {connected && <p>{t("Connected agents run on their own AI plan and use no NyxID credits for it.")}</p>}
    {payers.has(owner) && <>
      <p>{t("You pay for your agents’ work.")}</p>
      {billing && <Funding checks={checks} />}
    </>}
    {org && payers.has(org) && <>
      <p>{t("{{name}} pays for its agents with organization credits.", { name: card.audience.name })}</p>
      {billing && <OrganizationFunding id={org} checks={checks} />}
    </>}
  </div>;
}

export function WorkspaceCosts({ board, owner, member, department, departmentId, item, checks }: {
  checks: Checks;
  board: Board; owner?: Actor; member?: string | null; department?: Department; departmentId?: string | null; item?: Item;
}) {
  const billing = useAuthStore(s => isBillingAvailable(s.user));
  const info = useWorkspaceRead({ ...board, view: "workspace" }, workspace, { staleTime: Infinity });
  const id = departmentId ?? department?.id;
  const usage = useWorkspaceRead({ ...board, view: "period_use", filters: id ? { department: id } : undefined }, period);
  const place = info.data;
  const shared = owner?.type === "workspace";
  const organization = shared && place?.owner.type === "organization";
  const mine = shared ? place?.owner.type === "person" && place.owner.id === board.user :
    owner?.type === "member" && !!member && owner.id === member;
  return <div role="status" className="space-y-1 type-secondary text-text-secondary">
    <p>{mine ? t("You pay for this agent’s work.") : organization ? t("The organization pays for this agent’s work.")
      : shared ? t("The workspace owner pays for this agent’s work.") : owner?.type === "member"
        ? t("The agent’s owner pays for this work.")
        : t("The organization pays for its agents. Each personal agent’s owner pays for its work.")}</p>
    {place?.spend_unit === "credit" && <>
      {!mine && <p>{t("Eligible work uses free credits first, then paid credits.")}</p>}
      {billing && mine && <Funding checks={checks} />}
      {billing && organization && place.owner.id && <OrganizationFunding id={place.owner.id} checks={checks} />}
    </>}
    {(info.isLoading || usage.isLoading) ? <Checking checks={checks} /> : place && <Limits place={place} meters={usage.data?.limits} department={department} item={item} />}
    {(info.isError || usage.isError) && <p>{t("Couldn’t check all current limits.")}</p>}
  </div>;
}
