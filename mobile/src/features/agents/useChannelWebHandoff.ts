import { useCallback, useEffect, useRef, useState } from "react";
import { Alert, AppState, type AppStateStatus } from "react-native";
import { useQueryClient } from "@tanstack/react-query";
import * as WebBrowser from "expo-web-browser";
import { translateApp } from "../../i18n/appTranslation";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { getFrontendUrl } from "../../lib/domains";
import type { AssistantAgent } from "./agentContracts";
import { orgGuestSettingsKey } from "./orgGuestContracts";

export function canManageAgentChannels(agent: AssistantAgent): boolean {
  return (
    agent.status !== "destroyed" &&
    !agent.share_role &&
    agent.can_maintain === true &&
    (agent.owner_kind !== "org" || agent.org_role === "admin")
  );
}

type ChannelTarget = { agentId?: string; connectionId?: string };
type Handoff = {
  agentId?: string;
  epoch: number;
  leftApp: boolean;
  result?: WebBrowser.WebBrowserResultType;
};

export function useChannelWebHandoff() {
  const client = useQueryClient();
  const pending = useRef<Handoff | undefined>(undefined);
  const [opening, setOpening] = useState(false);

  const onAppState = useCallback(
    (state: AppStateStatus) => {
      const handoff = pending.current;
      if (!handoff) return;
      if (state !== "active") {
        handoff.leftApp = true;
        return;
      }
      // Android reports OPENED on launch. iOS reports CANCEL or DISMISS
      // when its browser closes, including when the app never backgrounds.
      if (
        !handoff.result ||
        (handoff.result === WebBrowser.WebBrowserResultType.OPENED &&
          !handoff.leftApp)
      )
        return;

      pending.current = undefined;
      setOpening(false);
      if (handoff.epoch !== getAuthEpoch()) return;

      void client.invalidateQueries({ queryKey: ["workspace", "agents"] });
      const historyKey = ["workspace", "drawer-chats", handoff.epoch];
      void client.invalidateQueries({
        queryKey: handoff.agentId
          ? [...historyKey, handoff.agentId]
          : historyKey,
      });
      void client.invalidateQueries({
        queryKey: orgGuestSettingsKey(handoff.epoch),
      });
    },
    [client],
  );

  useEffect(() => {
    const subscription = AppState.addEventListener("change", onAppState);
    return () => {
      subscription.remove();
      pending.current = undefined;
    };
  }, [onAppState]);

  async function openChannels(target: ChannelTarget = {}) {
    if (pending.current || AppState.currentState !== "active") return;
    const handoff: Handoff = {
      agentId: target.agentId,
      epoch: getAuthEpoch(),
      leftApp: false,
    };
    pending.current = handoff;
    setOpening(true);
    try {
      const url = new URL("/assistant", getFrontendUrl());
      if (url.protocol !== "https:" || url.username || url.password)
        throw new Error("Invalid channel management origin");

      if (target.agentId) {
        url.searchParams.set("agent", target.agentId);
        url.searchParams.set("details", "channels");
        if (target.connectionId)
          url.searchParams.set("connection", target.connectionId);
      } else {
        url.searchParams.set("panel", "nyxbot");
        url.searchParams.set("panelTab", "channels");
      }
      const result = await WebBrowser.openBrowserAsync(url.href);
      if (pending.current !== handoff) return;
      handoff.result = result.type;
      onAppState(AppState.currentState);
    } catch {
      if (pending.current !== handoff) return;
      pending.current = undefined;
      setOpening(false);
      if (handoff.epoch === getAuthEpoch())
        Alert.alert(
          translateApp("Could not open channel management. Try again."),
        );
    }
  }

  return { openChannels, opening };
}
