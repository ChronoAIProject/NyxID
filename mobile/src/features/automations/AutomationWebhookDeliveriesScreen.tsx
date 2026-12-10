import { useEffect, useRef, useState } from "react";
import { Alert } from "react-native";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import type { ContentScreenProps } from "../../app/navigationTypes";
import {
  SettingsGroup,
  SettingsPage,
  SettingsRow,
} from "../../components/settings/SettingsList";
import { Notice } from "../../components/workspace/WorkspaceUI";
import { usePullRefresh } from "../../hooks/usePullRefresh";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { localizedError } from "../../i18n/localizedError";
import { isApiError } from "../../lib/api/ApiError";
import {
  canReplayWebhookDelivery,
  createAutomationWebhookDeliveriesApi,
  type WebhookDelivery,
  type WebhookDeliveryHistory,
} from "../../lib/api/automationWebhookDeliveriesTransport";
import { requestJson } from "../../lib/api/http";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { AutomationLoading, useAutomationRuntime } from "./AutomationUI";
import { deviceTimezone, formatAutomationTime } from "./automationTime";

const deliveriesApi = createAutomationWebhookDeliveriesApi(requestJson);
type Props = ContentScreenProps<"AutomationWebhookDeliveries">;
type Feedback = "delivered" | "failed" | "pending" | "unavailable" | "unknown";

export function AutomationWebhookDeliveriesScreen({
  navigation,
  route,
}: Props) {
  const epoch = getAuthEpoch();
  return (
    <DeliveryHistory
      key={`${epoch}:${route.params.id}`}
      epoch={epoch}
      id={route.params.id}
      navigation={navigation}
    />
  );
}

function DeliveryHistory({
  epoch,
  id,
  navigation,
}: {
  epoch: number;
  id: string;
  navigation: Props["navigation"];
}) {
  const { t } = useAppLanguage();
  const runtime = useAutomationRuntime();
  const client = useQueryClient();
  const [page, setPage] = useState(1);
  const [sending, setSending] = useState(false);
  const [feedback, setFeedback] = useState<Feedback>();
  const [needsRefresh, setNeedsRefresh] = useState(false);
  const lock = useRef(false);
  const confirming = useRef(false);
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  function ensureAccount() {
    if (getAuthEpoch() !== epoch)
      throw localizedError("Session expired. Please sign in again.");
  }

  const queryKey = [
    "workspace",
    "webhook-deliveries",
    epoch,
    id,
    page,
  ] as const;
  const history = useQuery({
    queryKey,
    queryFn: ({ signal }) =>
      deliveriesApi.list(id, page, ensureAccount, signal),
    enabled: runtime.active && runtime.online,
    retry: false,
  });
  const data = history.data;
  const webhook = data?.webhook;

  async function refreshHistory() {
    const refreshed = await history.refetch();
    if (mounted.current && getAuthEpoch() === epoch)
      setNeedsRefresh(refreshed.isError);
  }
  const pull = usePullRefresh(refreshHistory);

  async function replay(delivery: WebhookDelivery, revision: number) {
    if (
      lock.current ||
      !mounted.current ||
      !navigation.isFocused() ||
      getAuthEpoch() !== epoch
    )
      return;
    lock.current = true;
    setSending(true);
    setFeedback(undefined);
    try {
      // Re-read the exact page after confirmation so stale access or retention
      // cached behind the alert cannot authorize the send.
      const current = await deliveriesApi.list(id, page, ensureAccount);
      if (
        !mounted.current ||
        !navigation.isFocused() ||
        getAuthEpoch() !== epoch
      )
        return;
      client.setQueryData(queryKey, current);
      const row = current.deliveries.find(
        ({ event_id }) => event_id === delivery.event_id,
      );
      if (
        !row ||
        row.attempts !== delivery.attempts ||
        current.webhook?.revision !== revision ||
        !canReplayWebhookDelivery(current, row)
      ) {
        setFeedback("unavailable");
        return;
      }
      const result = await deliveriesApi.replay(
        id,
        row,
        revision,
        ensureAccount,
      );
      if (mounted.current && getAuthEpoch() === epoch)
        setFeedback(result.status);
    } catch (error) {
      if (mounted.current && getAuthEpoch() === epoch) {
        const refused =
          isApiError(error) &&
          error.hasErrorEnvelope &&
          [403, 404, 409].includes(error.statusCode);
        setFeedback(refused ? "unavailable" : "unknown");
      }
    } finally {
      if (mounted.current && getAuthEpoch() === epoch) {
        await refreshHistory();
        if (mounted.current && getAuthEpoch() === epoch) setSending(false);
      }
      lock.current = false;
    }
  }

  function confirmReplay(
    delivery: WebhookDelivery,
    destination: NonNullable<WebhookDeliveryHistory["webhook"]>,
  ) {
    if (
      confirming.current ||
      lock.current ||
      !runtime.active ||
      !runtime.online
    )
      return;
    confirming.current = true;
    Alert.alert(
      t("Replay webhook delivery?"),
      t(
        "Send this event again to {{destination}}. The receiver may process it again.",
        { destination: destination.destination_origin },
      ),
      [
        {
          text: t("Cancel"),
          style: "cancel",
          onPress: () => {
            confirming.current = false;
          },
        },
        {
          text: t("Replay delivery"),
          onPress: () => {
            confirming.current = false;
            void replay(delivery, destination.revision);
          },
        },
      ],
    );
  }

  const messages = {
    delivered: t("Replay delivered successfully."),
    failed: t("Replay failed. Check the destination before trying again."),
    pending: t("Delivery is pending. Refresh the history to see the result."),
    unavailable: t(
      "This delivery is no longer available for replay. Review the refreshed history.",
    ),
    unknown: t(
      "Could not confirm the replay result. Check the history and the receiver before retrying.",
    ),
  };
  const status = {
    pending: t("Pending"),
    delivered: t("Delivered"),
    failed: t("Failed"),
  };

  return (
    <SettingsPage refreshing={pull.refreshing} onRefresh={pull.onRefresh}>
      {!runtime.online && (
        <Notice
          message={t("You’re offline. Reconnect to refresh automations.")}
        />
      )}
      {history.isPending && history.isFetching && <AutomationLoading />}
      {history.isError && (
        <Notice
          tone="error"
          message={t("Could not load webhook deliveries.")}
        />
      )}
      {sending && <Notice message={t("Replaying delivery…")} />}
      {feedback && (
        <Notice
          tone={
            feedback === "delivered"
              ? "success"
              : feedback === "pending"
                ? "info"
                : "error"
          }
          message={messages[feedback]}
        />
      )}
      <SettingsGroup inset={false}>
        <SettingsRow
          tone="action"
          label={t("Refresh")}
          disabled={!runtime.online || history.isFetching || sending}
          onPress={() => void refreshHistory()}
        />
      </SettingsGroup>
      {data && !webhook && (
        <Notice message={t("Webhook delivery details are unavailable.")} />
      )}
      {data && webhook && (
        <>
          <SettingsGroup
            title={webhook.trigger_label}
            inset={false}
            footer={
              !webhook.can_redeliver
                ? t("You have read-only access to webhook deliveries.")
                : undefined
            }
          >
            <SettingsRow
              label={t("Destination")}
              value={webhook.destination_origin}
            />
          </SettingsGroup>
          {data.deliveries.length === 0 && (
            <Notice message={t("No webhook deliveries on this page.")} />
          )}
          {data.deliveries.map((delivery) => (
            <SettingsGroup key={delivery.event_id} inset={false}>
              <SettingsRow
                label={t("Event ID")}
                value={delivery.event_id}
                selectable
              />
              <SettingsRow
                label={t("Status")}
                value={status[delivery.status]}
              />
              <SettingsRow
                label={t("Attempts")}
                value={String(delivery.attempts)}
              />
              <SettingsRow
                label={t("Updated")}
                value={formatAutomationTime(
                  delivery.updated_at,
                  deviceTimezone(),
                )}
              />
              {delivery.last_status_code !== null && (
                <SettingsRow
                  label={t("HTTP status")}
                  value={String(delivery.last_status_code)}
                />
              )}
              {webhook.can_redeliver &&
                (canReplayWebhookDelivery(data, delivery) ? (
                  <SettingsRow
                    label={t("Replay delivery")}
                    accessibilityLabel={t("Replay delivery {{event}}", {
                      event: delivery.event_id,
                    })}
                    tone="action"
                    disabled={
                      !runtime.active ||
                      !runtime.online ||
                      history.isError ||
                      history.isFetching ||
                      needsRefresh ||
                      sending
                    }
                    onPress={() => confirmReplay(delivery, webhook)}
                  />
                ) : (
                  <SettingsRow label={t("Replay unavailable")} />
                ))}
            </SettingsGroup>
          ))}
          {(page > 1 || page * data.per_page < data.total) && (
            <SettingsGroup inset={false}>
              {page > 1 && (
                <SettingsRow
                  label={t("Previous page")}
                  tone="action"
                  disabled={sending}
                  onPress={() => setPage(page - 1)}
                />
              )}
              {page * data.per_page < data.total && (
                <SettingsRow
                  label={t("Next page")}
                  tone="action"
                  disabled={sending}
                  onPress={() => setPage(page + 1)}
                />
              )}
            </SettingsGroup>
          )}
        </>
      )}
    </SettingsPage>
  );
}
