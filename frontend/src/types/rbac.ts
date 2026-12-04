import type { AppAuthorization } from "@/schemas/machine-grants";

export interface Role {
  readonly id: string;
  readonly name: string;
  readonly slug: string;
  readonly description: string | null;
  readonly permissions: readonly string[];
  readonly is_default: boolean;
  readonly is_system: boolean;
  readonly client_id: string | null;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface RoleListResponse {
  readonly roles: readonly Role[];
}

export interface Group {
  readonly id: string;
  readonly name: string;
  readonly slug: string;
  readonly description: string | null;
  readonly roles: readonly Role[];
  readonly parent_group_id: string | null;
  readonly member_count: number;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface GroupListResponse {
  readonly groups: readonly Group[];
}

export interface GroupMember {
  readonly id: string;
  readonly email: string;
  readonly display_name: string | null;
}

export interface GroupMembersResponse {
  readonly members: readonly GroupMember[];
  readonly total: number;
}

export interface UserRolesResponse {
  readonly direct_roles: readonly Role[];
  readonly inherited_roles: readonly Role[];
  readonly effective_permissions: readonly string[];
}

export interface UserGroupsResponse {
  readonly groups: readonly Group[];
}

export interface Consent {
  readonly authorization?: AppAuthorization;
  readonly id: string;
  readonly client_id: string;
  readonly client_name: string;
  readonly scopes: string;
  readonly allow_all_services: boolean;
  readonly allowed_service_ids: readonly string[];
  readonly allowed_services: readonly ConsentAllowedService[];
  readonly legacy_unrestricted: boolean;
  readonly granted_at: string;
  readonly expires_at: string | null;
}

export interface ConsentAllowedService {
  readonly id: string;
  readonly slug: string | null;
  readonly label: string;
  readonly catalog_service_name: string | null;
  readonly deleted: boolean;
  readonly disabled?: boolean;
}

export interface ConsentListResponse {
  readonly consents: readonly Consent[];
}

export interface CreateRoleRequest {
  readonly name: string;
  readonly slug: string;
  readonly description?: string;
  readonly permissions: readonly string[];
  readonly is_default?: boolean;
  readonly client_id?: string;
}

export interface UpdateRoleRequest {
  readonly name?: string;
  readonly slug?: string;
  readonly description?: string;
  readonly permissions?: readonly string[];
  readonly is_default?: boolean;
}

export interface CreateGroupRequest {
  readonly name: string;
  readonly slug: string;
  readonly description?: string;
  readonly role_ids: readonly string[];
  readonly parent_group_id?: string;
}

export interface UpdateGroupRequest {
  readonly name?: string;
  readonly slug?: string;
  readonly description?: string;
  readonly role_ids?: readonly string[];
  readonly parent_group_id?: string;
}

export interface RoleAssignmentResponse {
  readonly message: string;
}

export interface BulkAssignRequest {
  readonly all?: boolean;
  readonly user_ids?: readonly string[];
}

export interface BulkAssignResponse {
  readonly assigned_count: number;
  readonly already_assigned_count: number;
  readonly message: string;
}

export interface GroupMembershipResponse {
  readonly message: string;
}

export interface ConsentRevokeResponse {
  readonly message: string;
}
