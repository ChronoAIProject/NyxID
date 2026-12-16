import { useEffect, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { automationsApi } from "../../lib/api/automationsApi";
import type { AutomationSchedule } from "./automationContracts";
import {
  automationEditorSchedule,
  type AutomationEditorDraft,
} from "./automationEditorDraft";

export function useAutomationSchedulePreview(
  draft: AutomationEditorDraft,
  accountId: string | null,
) {
  const serialized = (() => {
    if (draft.source !== "schedule") return "";
    try {
      return JSON.stringify(automationEditorSchedule(draft));
    } catch {
      return "";
    }
  })();
  const [queryInput, setQueryInput] = useState("");
  useEffect(() => {
    const timer = setTimeout(() => setQueryInput(serialized), 350);
    return () => clearTimeout(timer);
  }, [serialized]);
  const enabled = !!serialized && queryInput === serialized;
  return useQuery({
    queryKey: [
      "workspace",
      "automation-schedule-preview",
      accountId,
      serialized,
    ],
    enabled: enabled && !!accountId,
    retry: false,
    queryFn: ({ signal }) =>
      automationsApi.preview(JSON.parse(serialized) as AutomationSchedule, {
        signal,
        expectedAccountId: accountId ?? undefined,
      }),
    gcTime: 0,
  });
}
