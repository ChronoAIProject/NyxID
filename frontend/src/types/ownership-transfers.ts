export type OwnershipResourceKind = "service" | "channel_bot" | "connection";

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
  readonly new_owner_user_id: string;
  readonly request_id: string;
  readonly expected_version: string;
}

export interface OwnershipTransferResult {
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

export interface IncomingOwnershipTransfer {
  readonly sender_display_name?: string;
  readonly sender_email?: string;
  readonly invitation_id: string;
  readonly resource_name: string;
  readonly resource_id: string;
  readonly resource_kind: OwnershipResourceKind;
  readonly previous_owner_user_id: string;
  readonly new_owner_user_id: string;
  readonly routes_to_retire: number;
  readonly expires_at: string;
}
