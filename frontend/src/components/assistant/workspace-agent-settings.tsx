import { useState } from "react";
import { useNyxBotAgent } from "@/hooks/use-nyxbot-agents";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { Button } from "@/components/ui/button";
import { AgentDetailsSheet } from "./nyxbot-agent-details";

export default function AgentSettings({ owner, id, tab }: { owner: string; id: string; tab: "overview" | "skills" }) {
  const [open, setOpen] = useState(true);
  const [deleted, setDeleted] = useState(false);
  const detail = useNyxBotAgent(id, !deleted, { refetchOnMount: "always" });
  const agent = detail.data?.agent;
  if (!deleted && !detail.isFetchedAfterMount) return <p role="status">{t("Loading…")}</p>;
  if (deleted || !detail.isSuccess || !agent || agent.id !== id || agent.owner_id !== owner ||
      agent.owner_kind !== "person" || agent.share_role || agent.status === "destroyed") {
    return <p role="alert">{t("This agent is not available to you.")}</p>;
  }
  return <>
    <p className="type-body">{agent.display_name || agent.name}</p>
    <Button aria-haspopup="dialog" onClick={() => setOpen(true)}>{t("Open agent details")}</Button>
    <AgentDetailsSheet agentId={id} agents={[agent]} tab={tab} open={open}
      onOpenChange={setOpen} onDeleted={() => setDeleted(true)} />
  </>;
}
