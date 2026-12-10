import { useRef, useState } from "react";
import { Switch } from "react-native";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import {
  SettingsGroup,
  SettingsRow,
} from "../../components/settings/SettingsList";
import { Notice } from "../../components/workspace/WorkspaceUI";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { requestJson } from "../../lib/api/http";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { localizedError } from "../../i18n/localizedError";
import { useAccountSecurityRefresh } from "../account/useAccountSecurityRefresh";
import {
  canEditSkillDraft,
  skillLearningAuthoritySchema,
  skillProposalSummarySchema,
  skillProposalsSchema,
} from "./skillDraft";

const configuration = z.object({
  enabled: z.boolean(),
  threshold: z.number().int().min(1).max(50),
  config_revision: z.number().int().nonnegative(),
});
const statusSchema = configuration.extend({
  ...skillLearningAuthoritySchema.shape,
  org_owned: skillLearningAuthoritySchema.shape.org_owned.optional(),
});

export function SkillLearning({
  agentId,
  active,
  onOpenWeb,
  onEdit,
}: {
  agentId: string;
  active: boolean;
  onOpenWeb: (proposalId?: string) => Promise<void>;
  onEdit: (proposalId: string) => void;
}) {
  const { t } = useAppLanguage();
  const client = useQueryClient();
  const epoch = getAuthEpoch();
  const path = `/assistant/nyxagent/agents/${encodeURIComponent(agentId)}/learning`;
  const key = ["workspace", "agent-learning", epoch, agentId] as const;
  const proposalsKey = [...key, "proposals"] as const;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const lock = useRef(false);
  const online = useRef(active);
  online.current = active;
  const fetchStatus = async (signal?: AbortSignal) =>
    statusSchema.parse(await requestJson(path, { signal }));
  const status = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => fetchStatus(signal),
    enabled: active,
    retry: false,
  });
  const proposals = useQuery({
    queryKey: proposalsKey,
    queryFn: async ({ signal }) => {
      const { proposals } = skillProposalsSchema.parse(
        await requestJson(`${path}/proposals`, { signal }),
      );
      return proposals.flatMap((item) => {
        const parsed = skillProposalSummarySchema.safeParse(item);
        if (!parsed.success || parsed.data.agent_id !== agentId) return [];
        return [
          {
            id: parsed.data.id,
            name: parsed.data.draft?.name,
            editable: canEditSkillDraft(parsed.data),
          },
        ];
      });
    },
    enabled:
      active && status.data?.available === true && status.data.can_maintain,
    retry: false,
  });
  const refresh = () => client.invalidateQueries({ queryKey: key });
  const scope = useAccountSecurityRefresh(() => {
    if (online.current) void refresh();
  });

  async function toggle(enabled: boolean) {
    const baseline = status.data;
    if (
      !baseline?.can_maintain ||
      !baseline.available ||
      status.isError ||
      lock.current ||
      !scope() ||
      !active
    )
      return;
    const ticket = scope.capture();
    function authorityGuard() {
      ticket.assertCurrent();
      if (!online.current) throw localizedError("Reconnect before saving.");
    }
    lock.current = true;
    setBusy(true);
    setError(undefined);
    try {
      const latest = await fetchStatus();
      authorityGuard();
      if (
        !latest.available ||
        !latest.can_maintain ||
        latest.config_revision !== baseline.config_revision ||
        latest.threshold !== baseline.threshold ||
        latest.enabled !== baseline.enabled
      ) {
        throw localizedError(
          "Learning settings changed. Review the current settings and try again.",
        );
      }
      const saved = configuration.parse(
        await requestJson(path, {
          method: "PUT",
          body: { enabled, threshold: latest.threshold },
          authorityGuard,
          retryOnAuthFailure: false,
        }),
      );
      authorityGuard();
      await client.cancelQueries({ queryKey: key, exact: true });
      authorityGuard();
      client.setQueryData(key, { ...latest, ...saved });
    } catch (cause) {
      if (ticket.isCurrent())
        setError(
          cause instanceof Error
            ? cause.message
            : t("The request could not be completed. Try again."),
        );
    } finally {
      await refresh();
      lock.current = false;
      if (epoch === getAuthEpoch()) setBusy(false);
    }
  }

  async function open(proposalId?: string) {
    await onOpenWeb(proposalId);
    if (epoch === getAuthEpoch()) await refresh();
  }

  return (
    <SettingsGroup
      title={t("Automatic learning")}
      footer={t(
        "Learning can suggest private skill drafts from eligible conversations.",
      )}
    >
      {status.data?.available ? (
        <SettingsRow
          label={t("Automatic learning")}
          accessory={
            <Switch
              accessibilityLabel={t("Automatic learning")}
              value={status.data.enabled}
              disabled={
                busy || !active || status.isError || !status.data.can_maintain
              }
              onValueChange={(value) => void toggle(value)}
            />
          }
        />
      ) : null}
      {error && <Notice tone="error" message={error} />}
      {(status.isError || proposals.isError) && (
        <>
          <Notice
            tone="error"
            message={t("Automatic learning is unavailable.")}
          />
          <SettingsRow
            label={t("Retry")}
            disabled={!active || busy}
            onPress={() => void refresh()}
          />
        </>
      )}
      {(status.data?.can_maintain ? (proposals.data ?? []) : []).map(
        (proposal) => (
          <SettingsRow
            key={proposal.id}
            label={proposal.name || t("Learning proposal")}
            disabled={!active || busy || status.isError || proposals.isError}
            onPress={() => {
              if (!scope()) return;
              if (status.data?.org_owned === false && proposal.editable)
                onEdit(proposal.id);
              else void open(proposal.id);
            }}
          />
        ),
      )}
      <SettingsRow
        label={t("Manage learning and drafts on the web")}
        disabled={!active || busy}
        onPress={() => void open()}
      />
    </SettingsGroup>
  );
}
