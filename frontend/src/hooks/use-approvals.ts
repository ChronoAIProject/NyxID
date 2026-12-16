import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useAuthStore } from "@/stores/auth-store";
import type { ServiceApprovers, ServiceApproversDraft } from "@/schemas/service-approvers";
import { api } from "@/lib/api-client";
import type {
  NotificationSettings,
  UpdateNotificationSettingsRequest,
  TelegramLinkResponse,
  TelegramDisconnectResponse,
  ApprovalRequestListResponse,
  ApprovalGrantListResponse,
  ApprovalDecideResponse,
  RevokeGrantResponse,
  ServiceApprovalConfigsResponse,
  SetServiceApprovalConfigResponse,
  DeleteServiceApprovalConfigResponse,
  PushDevicesResponse,
  RemoveDeviceResponse,
  ApprovalMode,
  ApprovalEffect,
  ApprovalRule,
} from "@/types/approvals";

// --- Notification Settings ---

export function useNotificationSettings(options: {
  enabled?: boolean;
  refetchInterval?: number;
} = {}) {
  return useQuery({
    ...options,
    queryKey: ["notifications", "settings"],
    queryFn: async (): Promise<NotificationSettings> => {
      return api.get<NotificationSettings>("/notifications/settings");
    },
  });
}

export function useUpdateNotificationSettings() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: async (
      data: UpdateNotificationSettingsRequest,
    ): Promise<NotificationSettings> => {
      return api.put<NotificationSettings>("/notifications/settings", data);
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({
        queryKey: ["notifications", "settings"],
      });
    },
  });
}

// --- Telegram Linking ---

export function useTelegramLink() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: async (): Promise<TelegramLinkResponse> => {
      return api.post<TelegramLinkResponse>("/notifications/telegram/link");
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({
        queryKey: ["notifications", "settings"],
      });
    },
  });
}

export function useTelegramDisconnect() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: async (): Promise<TelegramDisconnectResponse> => {
      return api.delete<TelegramDisconnectResponse>("/notifications/telegram");
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({
        queryKey: ["notifications", "settings"],
      });
    },
  });
}

// --- Push Devices ---

export function usePushDevices() {
  return useQuery({
    queryKey: ["notifications", "devices"],
    queryFn: async (): Promise<PushDevicesResponse> => {
      return api.get<PushDevicesResponse>("/notifications/devices");
    },
  });
}

export function useRemoveDevice() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: async (deviceId: string): Promise<RemoveDeviceResponse> => {
      return api.delete<RemoveDeviceResponse>(
        `/notifications/devices/${deviceId}`,
      );
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({
        queryKey: ["notifications", "devices"],
      });
      void queryClient.invalidateQueries({
        queryKey: ["notifications", "settings"],
      });
    },
  });
}

// --- Approval Requests ---

// No `refetchInterval` here by design: approval liveness is moving to a
// server-pushed SSE stream, so nothing in the app polls this endpoint.
// Cross-surface decisions (Telegram, mobile, another tab) land on the next
// window focus / mount until that stream ships. Local decisions still
// refresh immediately — `useDecideApproval` invalidates this key.
export function useApprovalRequests(
  page: number = 1,
  perPage: number = 20,
  status?: string,
) {
  return useQuery({
    queryKey: ["approvals", "requests", page, perPage, status],
    queryFn: async (): Promise<ApprovalRequestListResponse> => {
      const params = new URLSearchParams({
        page: String(page),
        per_page: String(perPage),
      });
      if (status) params.set("status", status);
      return api.get<ApprovalRequestListResponse>(
        `/approvals/requests?${params.toString()}`,
      );
    },
  });
}

export function useDecideApproval() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: async ({
      requestId,
      approved,
    }: {
      readonly requestId: string;
      readonly approved: boolean;
    }): Promise<ApprovalDecideResponse> => {
      return api.post<ApprovalDecideResponse>(
        `/approvals/requests/${requestId}/decide`,
        { approved },
      );
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({
        queryKey: ["approvals", "requests"],
      });
      void queryClient.invalidateQueries({
        queryKey: ["approvals", "grants"],
      });
      void queryClient.invalidateQueries({
        queryKey: ["assistant", "nyxagent"],
        predicate: (query) => query.queryKey[3] === "history",
      });
    },
  });
}

// --- Approval Grants ---

/**
 * List active approval grants. `orgId` scopes the list to one org, while
 * `includeAdminOrgs` unions the personal list with every org the caller
 * currently administers.
 */
export interface ApprovalGrantListOptions {
  readonly orgId?: string;
  readonly includeAdminOrgs?: boolean;
}

export function useApprovalGrants(
  page: number = 1,
  perPage: number = 20,
  options: ApprovalGrantListOptions = {},
) {
  const { orgId, includeAdminOrgs = false } = options;
  return useQuery({
    queryKey: [
      "approvals",
      "grants",
      page,
      perPage,
      orgId ?? "personal",
      includeAdminOrgs,
    ],
    queryFn: async (): Promise<ApprovalGrantListResponse> => {
      const params = new URLSearchParams({
        page: String(page),
        per_page: String(perPage),
      });
      if (orgId) params.set("org_id", orgId);
      if (includeAdminOrgs) params.set("include_admin_orgs", "true");
      return api.get<ApprovalGrantListResponse>(
        `/approvals/grants?${params.toString()}`,
      );
    },
  });
}

export function useRevokeGrant() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: async (params: {
      readonly grantId: string;
      /** When set, the grant is org-owned and the caller must be an
       *  admin of that org. */
      readonly orgId?: string;
    }): Promise<RevokeGrantResponse> => {
      const { grantId, orgId } = params;
      const path = orgId
        ? `/approvals/grants/${grantId}?org_id=${encodeURIComponent(orgId)}`
        : `/approvals/grants/${grantId}`;
      return api.delete<RevokeGrantResponse>(path);
    },
    onSuccess: () => {
      // Broad invalidate so personal, combined-admin-org, and single-org
      // grant lists all refresh after a revoke.
      void queryClient.invalidateQueries({
        queryKey: ["approvals", "grants"],
      });
    },
  });
}

// --- Per-Service Approval Configs ---

/**
 * List per-service approval configs. When `orgId` is set, lists configs
 * scoped to the given org instead of the caller's personal scope -- the
 * caller must be an admin of the org. Used by the org settings UI to
 * show approval policies on org-shared services.
 */
export function useServiceApprovalConfigs(orgId?: string) {
  return useQuery({
    queryKey: ["approvals", "service-configs", orgId ?? "personal"],
    queryFn: async (): Promise<ServiceApprovalConfigsResponse> => {
      const path = orgId
        ? `/approvals/service-configs?org_id=${encodeURIComponent(orgId)}`
        : "/approvals/service-configs";
      return api.get<ServiceApprovalConfigsResponse>(path);
    },
  });
}

export function useOrgServiceApprovers(orgId: string, serviceId: string) {
  const client = useQueryClient();
  const actor = useAuthStore((state) => state.user?.id);
  const key = ["approvals", "service-configs", orgId, serviceId, "approvers", actor];
  const authorityGuard = () => {
    if (!actor || useAuthStore.getState().user?.id !== actor) throw new Error("Account changed");
  };
  const path = `/approvals/service-configs/${encodeURIComponent(serviceId)}/approvers?org_id=${encodeURIComponent(orgId)}`;
  const policy = useQuery({
    queryKey: key,
    enabled: Boolean(actor),
    gcTime: 0,
    retry: false,
    queryFn: () => api.get<ServiceApprovers>(path, { authorityGuard }),
  });
  const replace = useMutation({
    mutationFn: (body: ServiceApproversDraft & { config_id: string; expected_revision: number }) =>
      api.put<ServiceApprovers>(path, body, { authorityGuard }),
    retry: false,
    onSuccess: async (saved) => {
      await client.cancelQueries({ queryKey: key });
      client.setQueryData(key, saved);
      void client.invalidateQueries({ queryKey: ["approvals", "requests"] });
      void client.invalidateQueries({ queryKey: ["approvals", "grants"] });
    },
  });
  return { policy, replace };
}

export function useSetServiceApprovalConfig() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: async ({
      serviceId,
      approvalRequired,
      approvalMode,
      rules,
      defaultEffect,
      grantExpiryDays,
      expectedRevision,
      disabled,
      orgId,
    }: {
      readonly serviceId: string;
      readonly approvalRequired?: boolean;
      readonly approvalMode?: ApprovalMode;
      readonly rules?: readonly ApprovalRule[];
      readonly defaultEffect?: ApprovalEffect | null;
      /** Days (1 to 365) a remembered approval lasts under this policy. */
      readonly grantExpiryDays?: number | null;
      readonly expectedRevision?: string;
      readonly disabled?: boolean;
      /** When set, the policy is set on the given org's behalf. Caller
       *  must be an admin of that org. The org's policy is dominant for
       *  org-shared services. */
      readonly orgId?: string;
    }): Promise<SetServiceApprovalConfigResponse> => {
      const path = orgId
        ? `/approvals/service-configs/${serviceId}?org_id=${encodeURIComponent(orgId)}`
        : `/approvals/service-configs/${serviceId}`;
      return api.put<SetServiceApprovalConfigResponse>(path, {
        ...(expectedRevision !== undefined ? { expected_revision: expectedRevision } : {}),
        ...(disabled !== undefined ? { disabled } : {}),
        ...(approvalRequired !== undefined
          ? { approval_required: approvalRequired }
          : {}),
        ...(approvalMode !== undefined ? { approval_mode: approvalMode } : {}),
        ...(rules !== undefined ? { rules } : {}),
        ...(defaultEffect !== undefined
          ? { default_effect: defaultEffect }
          : {}),
        ...(grantExpiryDays !== undefined
          ? { grant_expiry_days: grantExpiryDays }
          : {}),
      });
    },
    onSuccess: (_, variables) => {
      void queryClient.invalidateQueries({
        queryKey: ["approvals", "service-configs", variables.orgId ?? "personal"],
      });
    },
  });
}

export function useDeleteServiceApprovalConfig() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: async ({
      serviceId,
      orgId,
      expectedRevision,
    }: {
      readonly serviceId: string;
      readonly orgId?: string;
      readonly expectedRevision?: string;
    }): Promise<DeleteServiceApprovalConfigResponse> => {
      const path = orgId
        ? `/approvals/service-configs/${serviceId}?org_id=${encodeURIComponent(orgId)}`
        : `/approvals/service-configs/${serviceId}`;
      const suffix = expectedRevision === undefined ? "" : `${orgId ? "&" : "?"}expected_revision=${encodeURIComponent(expectedRevision)}`;
      return api.delete<DeleteServiceApprovalConfigResponse>(path + suffix);
    },
    onSuccess: (_, variables) => {
      void queryClient.invalidateQueries({
        queryKey: ["approvals", "service-configs", variables.orgId ?? "personal"],
      });
    },
  });
}

/**
 * Old replicas return 404: authoring stays unavailable until the whole fleet
 * supports it.
 */
export function useApprovalAuthoringCapabilities() {
  return useQuery({
    queryKey: ["approvals", "authoring-capabilities"],
    queryFn: () =>
      api.get<{
        personal_rules: boolean;
      }>("/approvals/capabilities"),
    staleTime: 0,
    retry: false,
  });
}
