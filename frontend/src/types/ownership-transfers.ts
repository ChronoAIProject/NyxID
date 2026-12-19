export type OwnershipResourceKind = "service" | "channel_bot" | "connection" | "specialist" | "automation";

export type AutomationPolicyReset = "thread_policy" | "confirmation_policy";

export interface AutomationManifest {
  readonly reset_policies: readonly AutomationPolicyReset[];
  readonly webhook: boolean;
  readonly was_active: boolean;
  readonly instruction: string;
  readonly schedule: import("@/schemas/automations").ScheduleSpec | null;
  readonly verification: { mode: string; location?: string; header_name?: string };
  readonly confirmation_policy: string;
  readonly thread_policy: string | null;
  readonly overlap: string;
  readonly occurrences: number;
  readonly chat_cleared: boolean;
  readonly notification: boolean;
  readonly nyxbot: boolean;
  readonly connection: boolean;
  readonly connection_slug: string | null;
  readonly choose_agent: boolean | null;
  readonly reconnect: boolean | null;
}

export interface ConnectionDependent {
  readonly id: string;
  readonly expires_at: string | null;
}

export interface ConnectionManifest {
  readonly slug: string;
  readonly credential_class: "bot_token" | "app_api_key" | "app_id_secret" | null;
  readonly endpoint_label: string | null;
  readonly key_label: string | null;
  readonly specialists: readonly ConnectionDependent[];
  readonly model_routes: readonly ConnectionDependent[];
  readonly agent_consents: readonly ConnectionDependent[];
  readonly key_read_grants: readonly ConnectionDependent[];
  readonly execution_permissions: readonly ConnectionDependent[];
  readonly agent_bindings: readonly ConnectionDependent[];
  readonly triggers: readonly ConnectionDependent[];
  readonly api_keys: readonly ConnectionDependent[];
}

export interface SpecialistManifest {
  readonly name: string;
  readonly display_name?: string | null;
  readonly description: string;
  readonly specialty?: string | null;
  readonly persona?: string | null;
  readonly voice_instructions?: string | null;
  readonly avatar?: { template: string; choices: Record<string, string> } | null;
  readonly organization: boolean;
  readonly model: string;
  readonly model_fallback?: boolean;
  readonly include_memory: boolean;
  readonly memory_count: number;
  readonly skills: readonly { name: string; version: string; visible?: boolean }[];
  readonly grants: readonly {
    id: string;
    name: string;
    outcome: "keep" | "map" | "drop" | "recipient";
    guest_level?: string | null;
    operations?: number | null;
    guest_operations?: number | null;
    targets: readonly { id: string; slug: string }[];
  }[];
  readonly bots: readonly {
    id: string;
    label: string;
    platform: string;
    routes_to_retire: number;
    blockers: readonly string[];
    moves_oauth_credential: boolean;
  }[];
}

export interface OwnershipResource {
  readonly id: string;
  readonly name: string;
  readonly owner_user_id: string;
  readonly owner_name?: string | null;
  readonly owner_email?: string | null;
  readonly platform: string | null;
  readonly slug: string | null;
}

export interface OwnershipTransferPreview {
  readonly connection?: ConnectionManifest;
  readonly automation?: AutomationManifest;
  readonly specialist?: SpecialistManifest;
  readonly resource_kind: OwnershipResourceKind;
  readonly resource_id: string;
  readonly name: string;
  readonly previous_owner_user_id: string;
  readonly previous_owner_name?: string;
  readonly new_owner_user_id: string;
  readonly destination_name: string;
  readonly destination_type: "person" | "org";
  readonly version: string;
  readonly routes_to_retire: number;
  readonly blockers: readonly string[];
  readonly effects: readonly string[];
}

export interface OwnershipTransferRequest {
  readonly include_memory?: boolean;
  readonly new_owner_user_id: string;
  readonly request_id: string;
  readonly expected_version: string;
}

export interface HandoverAction {
  readonly resolved?: boolean;
  readonly href?: string;
  readonly slot: string;
  readonly action: string;
  readonly slug: string | null;
  readonly affected: readonly string[];
}

export interface HandoverReceipt {
  readonly invitation_id: string;
  readonly items: readonly { slot: string; kind: string; destination_id: string | null }[];
  readonly checklist: readonly HandoverAction[];
}

export interface HandoverItem {
  readonly kind: OwnershipResourceKind;
  readonly slot: string;
  readonly name: string;
  readonly selected: boolean;
  readonly parents: readonly string[];
  readonly blockers: readonly string[];
  readonly specialist?: SpecialistManifest;
  readonly automation?: AutomationManifest;
}

export interface HandoverManifest {
  readonly preview_id: string;
  readonly version: string;
  readonly items: readonly HandoverItem[];
  readonly checklist: readonly HandoverAction[];
  readonly blockers: readonly string[];
  readonly blocked: boolean;
}

export interface OwnershipTransferResult {
  readonly handover?: HandoverReceipt;
  readonly destination_automation_id?: string;
  readonly reconfigure_webhook?: boolean;
  readonly reset_policies?: readonly AutomationPolicyReset[];
  readonly channels_paused?: boolean;
  readonly pending?: boolean;
  readonly transfer_id: string;
  readonly resource_kind: OwnershipResourceKind;
  readonly resource_id: string;
  readonly previous_owner_user_id: string;
  readonly new_owner_user_id: string;
  readonly retired_routes: number;
}

export interface OwnershipResourceList {
  readonly items: readonly OwnershipResource[];
  readonly next_offset: number | null;
}

export interface OwnershipDestination {
  readonly id: string;
  readonly display_name: string | null;
  readonly email: string;
  readonly is_active: boolean;
}

export interface OutgoingOwnershipTransfer {
  readonly takeover_org_id?: string;
  readonly handover_summary?: {
    readonly counts: Readonly<Record<string, number>>;
    readonly has_required_actions: boolean;
  };
  readonly invitation_id: string;
  readonly resource_name: string;
  readonly resource_id: string;
  readonly resource_kind: OwnershipResourceKind | "handover";
  readonly previous_owner_user_id: string;
  readonly new_owner_user_id: string;
  readonly expires_at: string;
}

export interface IncomingOwnershipTransfer extends OutgoingOwnershipTransfer {
  readonly takeover_admin?: string;
  readonly sender_display_name?: string;
  readonly sender_email?: string;
  readonly blockers?: readonly string[];
  readonly automation?: AutomationManifest;
  readonly specialist?: SpecialistManifest;
  readonly routes_to_retire: number;
}

export interface ClosedOwnershipTransfer {
  readonly invitation_id: string;
  readonly outcome: "declined" | "withdrawn";
}
