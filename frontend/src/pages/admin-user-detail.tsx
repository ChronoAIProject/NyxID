import { RefillDialog } from "@/components/admin-credits/refill-dialog";
import { useAdminCreditAccess } from "@/hooks/use-admin-credit-offers";
import { ModelPolicyEditor } from "@/components/assistant/model-policy-editor";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useAdminWorkspaceDeletion } from "@/components/shared/workspace-account-deletion";
import { AccountErasureProgress } from "@/components/shared/account-erasure-progress";
import {
  changedFields,
  describeChanges,
  hasFieldConflicts,
} from "@/lib/form-changes";
import { useChangeReview } from "@/components/shared/change-review-dialog";
import { useState } from "react";
import { useNavigate, useParams } from "@tanstack/react-router";
import { zodResolver } from "@hookform/resolvers/zod";
import {
  useAdminUser,
  useAdminUserSessions,
  useUpdateAdminUser,
  useSetUserRole,
  useSetUserStatus,
  useForcePasswordReset,
  useDeleteUser,
  useVerifyUserEmail,
  useRevokeUserSessions,
} from "@/hooks/use-admin";
import {
  useUserRoles,
  useUserGroups,
  useRoles,
  useAssignRole,
  useRevokeRole,
} from "@/hooks/use-rbac";
import { useAuthStore } from "@/stores/auth-store";
import { updateUserSchema, type UpdateUserFormData } from "@/schemas/admin";
import { formatDate, formatRelativeTime } from "@/lib/utils";
import { ApiError } from "@/lib/api-client";
import {
  resolvePlatformRole,
  canAdminWrite,
  type PlatformRole,
} from "@/types/api";
import { PageHeader } from "@/components/shared/page-header";
import { useBreadcrumbLabel } from "@/components/layout/dashboard-layout";
import { DetailSection } from "@/components/shared/detail-section";
import { DetailRow } from "@/components/shared/detail-row";
import { Skeleton } from "@/components/ui/skeleton";
import { Button, ButtonIcon } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  useAppForm,
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
} from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import {
  Pencil,
  Trash2,
  ShieldCheck,
  UserCheck,
  UserX,
  KeyRound,
  MailCheck,
  LogOut,
  AlertCircle,
} from "lucide-react";
import { BiometricIdentityIcon } from "@/components/icons/empty-state";
import { toast } from "sonner";

type ConfirmAction =
  | "set-role"
  | "toggle-status"
  | "delete"
  | "revoke-sessions"
  | "reset-password"
  | "verify-email"
  | null;

const ROLE_LABEL: Record<PlatformRole, string> = {
  get admin() { return translateUi("Admin"); },
  get operator() { return translateUi("Operator"); },
  get user() { return translateUi("User"); },
};

export function AdminUserDetailPage() {
  useUiTranslation();
  const { userId } = useParams({ strict: false }) as { userId: string };
  return <AdminUserDetailPageEditor key={userId} userId={userId} />;
}

function AdminUserDetailPageEditor({ userId }: { readonly userId: string }) {
  useUiTranslation();
  const navigate = useNavigate();
  const currentUser = useAuthStore((s) => s.user);

  const { data: user, isLoading } = useAdminUser(userId);
  const { data: sessionsData } = useAdminUserSessions(userId);

  const updateMutation = useUpdateAdminUser();
  const roleMutation = useSetUserRole();
  const statusMutation = useSetUserStatus();
  const passwordResetMutation = useForcePasswordReset();
  const deleteMutation = useDeleteUser();
  const verifyEmailMutation = useVerifyUserEmail();
  const revokeSessionsMutation = useRevokeUserSessions();

  const [editOpen, setEditOpen] = useState(false);
  const [confirmAction, setConfirmAction] = useState<ConfirmAction>(null);
  const workspaceDeletion = useAdminWorkspaceDeletion(confirmAction === "delete", userId);
  /// Role pending confirmation for the role-change dialog. `null` means no
  /// change is queued; a non-null value names the role the admin picked
  /// in the role select but hasn't confirmed yet.
  const [pendingRole, setPendingRole] = useState<PlatformRole | null>(null);

  const isSelf = currentUser?.id === userId;
  const canWrite = canAdminWrite(currentUser);
  const { showRefills } = useAdminCreditAccess(canWrite);
  const [refillOpen, setRefillOpen] = useState(false);
  const sessions = sessionsData?.sessions ?? [];

  useBreadcrumbLabel(user?.display_name ?? user?.email);

  const form = useAppForm<UpdateUserFormData>({
    resolver: zodResolver(updateUserSchema),
    defaultValues: {
      display_name: "",
      email: "",
      avatar_url: "",
    },
  });

  const normalize = (value: UpdateUserFormData) => ({
    display_name: value.display_name ?? "",
    email: value.email,
    avatar_url: value.avatar_url ?? "",
  });
  function editValues(): UpdateUserFormData {
    if (!user) return form.getValues();
    return {
      display_name: user.display_name ?? "",
      email: user.email,
      avatar_url: user.avatar_url ?? "",
    };
  }

  function openEditDialog() {
    if (!user) return;
    form.reset(editValues());
    editReview.cancel();
    setEditOpen(true);
  }

  const editReview = useChangeReview<
    Parameters<typeof updateMutation.mutateAsync>[0] & { before: object }
  >(
    async ({ before: _before, ...variables }) => {
      void _before;
      await updateMutation.mutateAsync(variables);
      toast.success(translateUi("User updated successfully"));
      setEditOpen(false);
    },
    (pending) =>
      !user ||
      hasFieldConflicts(pending.before, normalize(editValues()), pending.data),
    userId,
  );

  function handleEdit(data: UpdateUserFormData) {
    const before = normalize(
      form.formState.defaultValues as UpdateUserFormData,
    );
    const patch = changedFields(before, normalize(data));
    editReview.review(
      { userId, data: patch, before },
      describeChanges(before, patch),
    );
  }

  async function handleSetRole() {
    if (!user || !pendingRole) return;
    try {
      await roleMutation.mutateAsync({
        userId,
        role: pendingRole,
      });
      toast.success(translateUi("Role updated to {{value1}}", { value1: translateUi(ROLE_LABEL[pendingRole]) }));
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError ? err.message : "Failed to update role"),
      );
    } finally {
      setConfirmAction(null);
      setPendingRole(null);
    }
  }

  async function handleToggleStatus() {
    if (!user) return;
    try {
      await statusMutation.mutateAsync({
        userId,
        isActive: !user.is_active,
      });
      toast.success(
        translateUi(user.is_active
          ? "User disabled. Protected requests are rejected by the live account check."
          : "User enabled"),
      );
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError ? err.message : "Failed to update status"),
      );
    } finally {
      setConfirmAction(null);
    }
  }

  async function handlePasswordReset() {
    try {
      await passwordResetMutation.mutateAsync(userId);
      toast.success(translateUi("Password reset initiated"));
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError ? err.message : "Failed to reset password"),
      );
    } finally {
      setConfirmAction(null);
    }
  }

  async function handleDelete() {
    try {
      await deleteMutation.mutateAsync(workspaceDeletion.body ? { userId, body: workspaceDeletion.body } : userId);
      toast.success(translateUi("Account deletion accepted. Inspect erasure progress for verified completion."));
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError ? err.message : "Failed to delete user"),
      );
    } finally {
      workspaceDeletion.reset();
      setConfirmAction(null);
    }
  }

  async function handleVerifyEmail() {
    try {
      await verifyEmailMutation.mutateAsync(userId);
      toast.success(translateUi("Email verified"));
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError ? err.message : "Failed to verify email"),
      );
    } finally {
      setConfirmAction(null);
    }
  }

  async function handleRevokeSessions() {
    try {
      const result = await revokeSessionsMutation.mutateAsync(userId);
      toast.success(
        translateUi("{{value1}} session(s) revoked. Session-bound access is blocked on the next protected request. Credentials without a session binding have separate revocation controls.", { value1: String(result.revoked_count) }),
      );
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError ? err.message : "Failed to revoke sessions"),
      );
    } finally {
      setConfirmAction(null);
    }
  }

  if (isLoading && !user) {
    return (
      <div className="space-y-6">
        <Skeleton className="h-10 w-64" />
        <Skeleton className="h-64 w-full" />
        <Skeleton className="h-48 w-full" />
      </div>
    );
  }

  if (!user) {
    return (
      <div className="flex flex-col items-center justify-center py-16 text-center">
        <AlertCircle className="mb-4 h-12 w-12 text-muted-foreground/50" />
        <h3 className="mb-2 font-display type-card-title">{translateUi("Account source unavailable")}</h3>
        <p className="mb-4 text-14 text-muted-foreground">{translateUi("Source absence does not establish erasure completion. Inspect durable progress below.")}</p>
        <Button
          variant="outline"
          onClick={() => void navigate({ to: "/admin/users" })}
        >{translateUi("Back to Users")}</Button>
        <AccountErasureProgress userId={userId} />
      </div>
    );
  }

  return (
    <div className="space-y-8">
      <AccountErasureProgress userId={userId} />
      <PageHeader
        title={user.display_name ?? user.email}
        description={user.display_name ? user.email : undefined}
        actions={
          canWrite ? (
            <>
              {showRefills && (
                <Button variant="outline" onClick={() => setRefillOpen(true)}>
                  {translateUi("Refill credits")}
                </Button>
              )}
              <Button variant="outline" onClick={openEditDialog}>
                <ButtonIcon>
                  <Pencil className="h-3 w-3" />
                </ButtonIcon>{translateUi("Edit")}</Button>
              {!isSelf && (
                <Button
                  variant="destructive"
                  onClick={() => setConfirmAction("delete")}
                >
                  <ButtonIcon variant="destructive">
                    <Trash2 className="h-3 w-3 text-destructive" />
                  </ButtonIcon>{translateUi("Delete")}</Button>
              )}
            </>
          ) : null
        }
      />

      {showRefills && refillOpen && (
        <RefillDialog
          key={currentUser?.id}
          start={{ choices: user.slug
            ? { target_kind: "org_members", target_org_ids: [user.id] }
            : { target_kind: "selected_users", target_user_ids: [user.id] }
          }}
          onClose={() => setRefillOpen(false)}
        />
      )}

      <DetailSection title={translateUi("User Information")}>
        <DetailRow label={translateUi("ID")} value={user.id} copyable />
        <DetailRow label={translateUi("Email")} value={user.email} copyable />
        <DetailRow
          label={translateUi("Display Name")}
          value={user.display_name ?? "Not set"}
        />
        <DetailRow
          label={translateUi("Status")}
          value={user.is_active ? "Active" : "Disabled"}
          badge
          badgeVariant={user.is_active ? "success" : "destructive"}
        />
        {(() => {
          const role = resolvePlatformRole(user);
          const variant: "default" | "secondary" =
            role === "admin" ? "default" : "secondary";
          return (
            <DetailRow
              label={translateUi("Role")}
              value={ROLE_LABEL[role]}
              badge
              badgeVariant={variant}
            />
          );
        })()}
        <DetailRow
          label={translateUi("Email Verified")}
          value={user.email_verified ? "Verified" : "Unverified"}
          badge
          badgeVariant={user.email_verified ? "success" : "warning"}
        />
        <DetailRow
          label={translateUi("MFA")}
          value={user.mfa_enabled ? "Enabled" : "Disabled"}
          badge
          badgeVariant={user.mfa_enabled ? "success" : "secondary"}
        />
        <DetailRow label={translateUi("Created")} value={formatDate(user.created_at)} />
        <DetailRow label={translateUi("Last Login")} value={formatDate(user.last_login_at)} />
      </DetailSection>

      {canWrite && (
        <>
          <DetailSection title={translateUi("Actions")}>
            <div className="flex flex-wrap items-center gap-2 px-4 py-3">
              {!isSelf && (
                <>
                  <div className="flex items-center gap-2">
                    <ShieldCheck className="h-3 w-3 text-muted-foreground" />
                    <Select
                      value={resolvePlatformRole(user)}
                      onValueChange={(value) => {
                        const next = value as PlatformRole;
                        if (next === resolvePlatformRole(user)) return;
                        setPendingRole(next);
                        setConfirmAction("set-role");
                      }}
                    >
                      <SelectTrigger className="h-8 w-[180px]">
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        <SelectItem value="user">{translateUi("User")}</SelectItem>
                        <SelectItem value="operator">{translateUi("Operator (read-only)")}</SelectItem>
                        <SelectItem value="admin">{translateUi("Admin")}</SelectItem>
                      </SelectContent>
                    </Select>
                  </div>
                  <Button
                    variant="outline"
                    onClick={() => setConfirmAction("toggle-status")}
                  >
                    <ButtonIcon>
                      {user.is_active ? (
                        <UserX className="h-3 w-3" />
                      ) : (
                        <UserCheck className="h-3 w-3" />
                      )}
                    </ButtonIcon>
                    {user.is_active ? translateUi("Disable") : translateUi("Enable")}
                  </Button>
                </>
              )}
              {!user.email_verified && (
                <Button
                  variant="outline"
                  onClick={() => setConfirmAction("verify-email")}
                >
                  <ButtonIcon>
                    <MailCheck className="h-3 w-3" />
                  </ButtonIcon>{translateUi("Verify Email")}</Button>
              )}
              <Button
                variant="outline"
                onClick={() => setConfirmAction("reset-password")}
              >
                <ButtonIcon>
                  <KeyRound className="h-3 w-3" />
                </ButtonIcon>{translateUi("Reset Password")}</Button>
              <Button
                variant="outline"
                onClick={() => setConfirmAction("revoke-sessions")}
              >
                <ButtonIcon>
                  <LogOut className="h-3 w-3" />
                </ButtonIcon>{translateUi("Revoke Sessions")}</Button>
            </div>
          </DetailSection>
        </>
      )}

      {canWrite && <ModelPolicyEditor path={`/admin/users/${encodeURIComponent(userId)}/assistant/model-policy`} override />}
      <UserRolesSection userId={userId} canWrite={canWrite} />

      <UserGroupsSection userId={userId} />

      <DetailSection title={translateUi("Sessions")}>
        {sessions.length === 0 ? (
          <div className="flex flex-col items-center justify-center gap-1 py-8 text-center">
            <BiometricIdentityIcon className="h-48 w-48 text-muted-foreground" />
            <p className="text-14 text-muted-foreground">{translateUi("No sessions found.")}</p>
          </div>
        ) : (
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>{translateUi("IP Address")}</TableHead>
                <TableHead>{translateUi("User Agent")}</TableHead>
                <TableHead>{translateUi("Created")}</TableHead>
                <TableHead>{translateUi("Expires")}</TableHead>
                <TableHead>{translateUi("Last Active")}</TableHead>
                <TableHead>{translateUi("Status")}</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {sessions.map((session) => (
                <TableRow key={session.id}>
                  <TableCell className="font-mono text-14">
                    {session.ip_address ?? "--"}
                  </TableCell>
                  <TableCell
                    className="max-w-[200px] truncate text-14"
                    title={session.user_agent ?? undefined}
                  >
                    {session.user_agent ?? "--"}
                  </TableCell>
                  <TableCell className="text-muted-foreground text-14">
                    {formatRelativeTime(session.created_at)}
                  </TableCell>
                  <TableCell className="text-muted-foreground text-14">
                    {formatDate(session.expires_at)}
                  </TableCell>
                  <TableCell className="text-muted-foreground text-14">
                    {formatRelativeTime(session.last_active_at)}
                  </TableCell>
                  <TableCell>
                    <Badge
                      variant={session.revoked ? "destructive" : "success"}
                    >
                      {session.revoked ? translateUi("Revoked") : translateUi("Active")}
                    </Badge>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        )}
      </DetailSection>

      {/* Edit Dialog */}
      {editReview.dialog}
      <Dialog open={editOpen} onOpenChange={setEditOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{translateUi("Edit User")}</DialogTitle>
            <DialogDescription>{translateUi("Update user profile fields for ")}{user.email}.
            </DialogDescription>
          </DialogHeader>
          <Form {...form}>
            <form
              onSubmit={form.handleSubmit((data) => void handleEdit(data))}
              className="space-y-4"
            >
              <FormField
                control={form.control}
                name="display_name"
                render={({ field }) => (
                  <FormItem>
                    <FormLabel>{translateUi("Display Name")}</FormLabel>
                    <FormControl>
                      <Input placeholder={translateUi("Display name")} {...field} />
                    </FormControl>
                    <FormMessage />
                  </FormItem>
                )}
              />
              <FormField
                control={form.control}
                name="email"
                render={({ field }) => (
                  <FormItem>
                    <FormLabel>{translateUi("Email")}</FormLabel>
                    <FormControl>
                      <Input placeholder={translateUi("user@example.com")} {...field} />
                    </FormControl>
                    <FormMessage />
                  </FormItem>
                )}
              />
              <FormField
                control={form.control}
                name="avatar_url"
                render={({ field }) => (
                  <FormItem>
                    <FormLabel>{translateUi("Avatar URL")}</FormLabel>
                    <FormControl>
                      <Input placeholder="https://..." {...field} />
                    </FormControl>
                    <FormMessage />
                  </FormItem>
                )}
              />
              <DialogFooter>
                <Button
                  type="button"
                  variant="outline"
                  onClick={() => setEditOpen(false)}
                >{translateUi("Cancel")}</Button>
                <Button
                  type="submit"
                  variant="primary"
                  isLoading={updateMutation.isPending}
                >{translateUi("Save Changes")}</Button>
              </DialogFooter>
            </form>
          </Form>
        </DialogContent>
      </Dialog>

      {/* Confirmation Dialogs */}
      {pendingRole &&
        (() => {
          const currentRole = resolvePlatformRole(user);
          return (
            <ConfirmDialog
              open={confirmAction === "set-role"}
              onOpenChange={(open) => {
                if (!open) {
                  setConfirmAction(null);
                  setPendingRole(null);
                }
              }}
              title={translateUi("Change role to {{value1}}", { value1: ROLE_LABEL[pendingRole] })}
              description={translateUi("Are you sure you want to change {{value1}} from {{value2}} to {{value3}}?", { value1: user.email, value2: ROLE_LABEL[currentRole], value3: ROLE_LABEL[pendingRole] })}
              confirmLabel={translateUi("Change to {{value1}}", { value1: ROLE_LABEL[pendingRole] })}
              variant="destructive"
              isPending={roleMutation.isPending}
              onConfirm={() => void handleSetRole()}
            />
          );
        })()}

      <ConfirmDialog
        open={confirmAction === "toggle-status"}
        onOpenChange={(open) => {
          if (!open) setConfirmAction(null);
        }}
        title={user.is_active ? translateUi("Disable User") : translateUi("Enable User")}
        description={
          user.is_active
            ? translateUi("Are you sure you want to disable {{value1}}? They will be immediately logged out.", { value1: user.email })
            : translateUi("Are you sure you want to enable {{value1}}?", { value1: user.email })
        }
        confirmLabel={user.is_active ? translateUi("Disable") : translateUi("Enable")}
        variant="destructive"
        isPending={statusMutation.isPending}
        onConfirm={() => void handleToggleStatus()}
      />

      <ConfirmDialog
        open={confirmAction === "delete"}
        details={workspaceDeletion.content}
        blocked={workspaceDeletion.blocked}
        onOpenChange={(open) => {
          if (!open) { workspaceDeletion.reset(); setConfirmAction(null); }
        }}
        title={translateUi("Delete User")}
        description={translateUi("Are you sure you want to permanently delete {{value1}}? This cannot be undone. All sessions, tokens, connections, and API keys will be deleted.", { value1: user.email })}
        confirmLabel={translateUi("Delete User")}
        variant="destructive"
        isPending={deleteMutation.isPending}
        onConfirm={() => void handleDelete()}
      />

      <ConfirmDialog
        open={confirmAction === "revoke-sessions"}
        onOpenChange={(open) => {
          if (!open) setConfirmAction(null);
        }}
        title={translateUi("Revoke All Sessions")}
        description={translateUi("Are you sure you want to revoke all sessions for {{value1}}? They will be immediately logged out.", { value1: user.email })}
        confirmLabel={translateUi("Revoke Sessions")}
        variant="destructive"
        isPending={revokeSessionsMutation.isPending}
        onConfirm={() => void handleRevokeSessions()}
      />

      <ConfirmDialog
        open={confirmAction === "reset-password"}
        onOpenChange={(open) => {
          if (!open) setConfirmAction(null);
        }}
        title={translateUi("Force Password Reset")}
        description={translateUi("Send a password reset email to {{value1}}? Their current sessions will be revoked.", { value1: user.email })}
        confirmLabel={translateUi("Reset Password")}
        variant="destructive"
        isPending={passwordResetMutation.isPending}
        onConfirm={() => void handlePasswordReset()}
      />

      <ConfirmDialog
        open={confirmAction === "verify-email"}
        onOpenChange={(open) => {
          if (!open) setConfirmAction(null);
        }}
        title={translateUi("Verify Email")}
        description={translateUi("Manually verify the email address for {{value1}}?", { value1: user.email })}
        confirmLabel={translateUi("Verify Email")}
        variant="destructive"
        isPending={verifyEmailMutation.isPending}
        onConfirm={() => void handleVerifyEmail()}
      />
    </div>
  );
}

// Admin, Operator and User change through the Platform Role select; every
// other role, including the seeded Credits Manager, is revoked here.
const PLATFORM_ROLE_SLUGS = new Set(["admin", "operator", "user"]);

function isPlatformRole(role: {
  readonly is_system: boolean;
  readonly slug: string;
}) {
  return role.is_system && PLATFORM_ROLE_SLUGS.has(role.slug);
}

function UserRolesSection({
  userId,
  canWrite,
}: {
  readonly userId: string;
  readonly canWrite: boolean;
}) {
  useUiTranslation();
  const { data: userRolesData, isLoading } = useUserRoles(userId);
  const { data: allRolesData } = useRoles();
  const assignMutation = useAssignRole();
  const revokeMutation = useRevokeRole();
  const [assignOpen, setAssignOpen] = useState(false);
  const [selectedRoleId, setSelectedRoleId] = useState("");

  const directRoles = userRolesData?.direct_roles ?? [];
  const inheritedRoles = userRolesData?.inherited_roles ?? [];
  const effectivePermissions = userRolesData?.effective_permissions ?? [];
  const allRoles = allRolesData?.roles ?? [];

  const assignedRoleIds = new Set(directRoles.map((r) => r.id));
  const availableRoles = allRoles.filter((r) => !assignedRoleIds.has(r.id));

  async function handleAssign() {
    if (!selectedRoleId) return;
    try {
      await assignMutation.mutateAsync({ userId, roleId: selectedRoleId });
      toast.success(translateUi("Role assigned"));
      setSelectedRoleId("");
      setAssignOpen(false);
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError ? err.message : "Failed to assign role"),
      );
    }
  }

  async function handleRevoke(roleId: string) {
    try {
      await revokeMutation.mutateAsync({ userId, roleId });
      toast.success(translateUi("Role revoked"));
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError ? err.message : "Failed to revoke role"),
      );
    }
  }

  if (isLoading) {
    return (
      <DetailSection title={translateUi("Roles")}>
        <Skeleton className="h-20 w-full" />
      </DetailSection>
    );
  }

  return (
    <DetailSection title={translateUi("Roles")}>
      <div className="space-y-3 px-4 py-3">
        {canWrite && (
          <div>
            <Button
              size="sm"
              variant="outline"
              onClick={() => setAssignOpen(true)}
            >{translateUi("Assign Role")}</Button>
          </div>
        )}

        {directRoles.length > 0 && (
          <div>
            <p className="mb-1 type-secondary-emphasis text-muted-foreground">{translateUi("Direct Roles")}</p>
            <div className="flex flex-wrap gap-2">
              {directRoles.map((role) => (
                <Badge key={role.id} variant="default" className="gap-1">
                  {role.name}
                  {canWrite && !isPlatformRole(role) && (
                    <button
                      type="button"
                      className="ml-1 rounded-full hover:bg-primary-foreground/20 disabled:opacity-50"
                      onClick={() => void handleRevoke(role.id)}
                      disabled={revokeMutation.isPending}
                      aria-label={translateUi("Revoke {{value1}}", { value1: role.name })}
                    >
                      x
                    </button>
                  )}
                </Badge>
              ))}
            </div>
          </div>
        )}

        {inheritedRoles.length > 0 && (
          <div>
            <p className="mb-1 type-secondary-emphasis text-muted-foreground">{translateUi("Inherited from Groups")}</p>
            <div className="flex flex-wrap gap-2">
              {inheritedRoles.map((role) => (
                <Badge key={role.id} variant="secondary">
                  {role.name}
                </Badge>
              ))}
            </div>
          </div>
        )}

        {effectivePermissions.length > 0 && (
          <div>
            <p className="mb-1 type-secondary-emphasis text-muted-foreground">{translateUi("Effective Permissions")}</p>
            <div className="flex flex-wrap gap-1">
              {effectivePermissions.map((perm) => (
                <Badge
                  key={perm}
                  variant="secondary"
                  className="font-mono text-12"
                >
                  {perm}
                </Badge>
              ))}
            </div>
          </div>
        )}

        {directRoles.length === 0 && inheritedRoles.length === 0 && (
          <p className="text-14 text-muted-foreground">{translateUi("No roles assigned.")}</p>
        )}
      </div>

      <Dialog open={assignOpen} onOpenChange={setAssignOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{translateUi("Assign Role")}</DialogTitle>
            <DialogDescription>{translateUi("Select a role to assign to this user.")}</DialogDescription>
          </DialogHeader>
          <div className="space-y-4">
            <Select value={selectedRoleId} onValueChange={setSelectedRoleId}>
              <SelectTrigger>
                <SelectValue placeholder={translateUi("Select a role...")} />
              </SelectTrigger>
              <SelectContent>
                {availableRoles.map((role) => (
                  <SelectItem key={role.id} value={role.id}>
                    {role.name} ({role.slug})
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <DialogFooter>
            <Button variant="outline" onClick={() => setAssignOpen(false)}>{translateUi("Cancel")}</Button>
            <Button
              onClick={() => void handleAssign()}
              disabled={!selectedRoleId}
              isLoading={assignMutation.isPending}
            >{translateUi("Assign Role")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </DetailSection>
  );
}

// This section is read-only: group membership is mutated from the group
// detail page, not here. No `canWrite` prop needed today; add one when
// inline write controls show up on this page.
function UserGroupsSection({ userId }: { readonly userId: string }) {
  useUiTranslation();
  const { data: userGroupsData, isLoading } = useUserGroups(userId);
  const groups = userGroupsData?.groups ?? [];

  if (isLoading) {
    return (
      <DetailSection title={translateUi("Groups")}>
        <Skeleton className="h-20 w-full" />
      </DetailSection>
    );
  }

  return (
    <DetailSection title={translateUi("Groups")}>
      <div className="px-4 py-3">
        {groups.length === 0 ? (
          <p className="text-14 text-muted-foreground">{translateUi("No group memberships.")}</p>
        ) : (
          <div className="flex flex-wrap gap-2">
            {groups.map((group) => (
              <Badge key={group.id} variant="secondary">
                {group.name}
                {group.roles.length > 0 && (
                  <span className="ml-1 text-muted-foreground">
                    ({group.roles.map((r) => r.name).join(", ")})
                  </span>
                )}
              </Badge>
            ))}
          </div>
        )}
      </div>
    </DetailSection>
  );
}

interface ConfirmDialogProps {
  readonly details?: React.ReactNode;
  readonly blocked?: boolean;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly title: string;
  readonly description: string;
  readonly confirmLabel: string;
  readonly variant: "default" | "destructive";
  readonly isPending: boolean;
  readonly onConfirm: () => void;
}

function ConfirmDialog({
  details, blocked,
  open,
  onOpenChange,
  title,
  description,
  confirmLabel,
  variant,
  isPending,
  onConfirm,
}: ConfirmDialogProps) {
  useUiTranslation();
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>
        {details}
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>{translateUi("Cancel")}</Button>
          <Button variant={variant} disabled={blocked} onClick={onConfirm} isLoading={isPending}>
            {confirmLabel}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
