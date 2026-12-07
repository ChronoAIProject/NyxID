import { ErrorBanner } from "@/components/shared/error-banner";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { zodResolver } from "@hookform/resolvers/zod";
import { PageHeader } from "@/components/shared/page-header";
import { AddCtaButton } from "@/components/shared/add-cta-button";
import { OrgScopeSelect } from "@/components/shared/org-scope-select";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { Badge } from "@/components/ui/badge";
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
} from "@/components/ui/dialog";
import {
  Form,
  FormField,
  FormItem,
  FormControl,
  FormLabel,
  FormMessage,
  useAppForm,
} from "@/components/ui/form";
import {
  useSavedLogins,
  saveLogin,
  useDeleteSavedLogin,
} from "@/hooks/use-saved-logins";
import {
  savedLoginSchema,
  SAVED_LOGIN_RESIDUAL,
  type SavedLogin,
  type SavedLoginInput,
} from "@/schemas/saved-logins";

export function SavedLoginsPage({
  loginId,
  onCloseLinkedLogin,
}: {
  readonly loginId?: string;
  readonly onCloseLinkedLogin?: () => void;
}) {
  useUiTranslation();
  const [owner, setOwner] = useState<string | null>(null);
  const logins = useSavedLogins(owner);
  const remove = useDeleteSavedLogin();
  const [editing, setEditing] = useState<SavedLogin | "new">();
  const [deleting, setDeleting] = useState<SavedLogin>();
  return (
    <div className="space-y-6">
      <PageHeader
        title={translateUi("Saved logins")}
        description={translateUi("Let NyxBot sign in to approved websites. Specialists need an explicit grant. Never put a password in chat.")}
        actions={
          <AddCtaButton label={translateUi("Add login")} onClick={() => setEditing("new")} />
        }
      />
      <div className="max-w-xs">
        <OrgScopeSelect value={owner} onChange={setOwner} />
      </div>
      <p className="rounded-lg border border-border p-4 text-14 text-muted-foreground">
        {translateUi(SAVED_LOGIN_RESIDUAL)}
      </p>
      {logins.isLoading ? (
        <p className="text-14">{translateUi("Loading saved logins…")}</p>
      ) : null}
      {logins.error || remove.error ? (
        <ErrorBanner message={(logins.error ?? remove.error)?.message ?? translateUi("Saved logins could not be loaded.")} onRetry={logins.error ? () => void logins.refetch() : undefined} />
      ) : null}
      {!logins.isLoading && !logins.error && !logins.data?.length ? (
        <p className="text-14 text-muted-foreground">{translateUi("No saved logins in this account.")}</p>
      ) : null}
      <div className="grid gap-4 sm:grid-cols-2">
        {logins.data?.map((login) => (
          <SavedLoginCard
            key={login.id}
            login={login}
            onEdit={setEditing}
            onDelete={setDeleting}
          />
        ))}
      </div>
      {editing ? (
        <LoginEditor
          key={editing === "new" ? "new" : editing.id}
          login={editing === "new" ? undefined : editing}
          owner={owner}
          onClose={() => setEditing(undefined)}
        />
      ) : null}
      {loginId && onCloseLinkedLogin && !editing && !deleting ? (
        <LinkedLoginEditor key={loginId} id={loginId} onClose={onCloseLinkedLogin} />
      ) : null}
      <Dialog
        open={Boolean(deleting)}
        onOpenChange={(open) => {
          if (!open) setDeleting(undefined);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{translateUi("Delete ")}{deleting?.label}?</DialogTitle>
            <DialogDescription>{translateUi("This removes the saved login and its specialist grants.")}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="ghost" onClick={() => setDeleting(undefined)}>{translateUi("Cancel")}</Button>
            <Button
              variant="destructive"
              isLoading={remove.isPending}
              onClick={() => {
                if (deleting)
                  void remove
                    .mutateAsync(deleting.id)
                    .then(() => setDeleting(undefined))
                    .catch(() => undefined);
              }}
            >{translateUi("Delete login")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

function LinkedLoginEditor({ id, onClose }: {
  readonly id: string;
  readonly onClose: () => void;
}) {
  const logins = useSavedLogins("all", true, "always");
  const login = logins.data?.find((row) => row.id === id);
  if (logins.error) {
    return (
      <ErrorBanner message={translateUi("Saved logins could not be loaded.")} onRetry={() => void logins.refetch()} />
    );
  }
  if (!logins.isFetchedAfterMount) {
    return <p role="status">{translateUi("Loading saved logins…")}</p>;
  }
  if (!login) {
    return <p role="status">{translateUi("This saved login is unavailable in your account.")}</p>;
  }
  return <LoginEditor login={login} owner={null} onClose={onClose} />;
}

function SavedLoginCard({
  login,
  onEdit,
  onDelete,
}: {
  readonly login: SavedLogin;
  readonly onEdit: (login: SavedLogin) => void;
  readonly onDelete: (login: SavedLogin) => void;
}) {
  useUiTranslation();
  return (
    <article className="space-y-3 rounded-xl border border-border bg-card p-4">
      <h2 className="font-display type-card-title">{login.label}</h2>
      <p className="break-all text-14 text-muted-foreground">
        {login.allowed_origins.join(", ")}
      </p>
      <p className="text-14">{translateUi("Username ")}{login.username_hint}</p>
      <div className="flex flex-wrap gap-2">
        {login.has_password ? (
          <Badge variant="secondary">{translateUi("Password set")}</Badge>
        ) : null}
        {login.has_totp ? (
          <Badge variant="secondary">{translateUi("One-time codes")}</Badge>
        ) : null}
        {login.confirm_each_sign_in ? (
          <Badge variant="info">{translateUi("Confirm each sign-in")}</Badge>
        ) : null}
      </div>
      <div className="flex gap-2">
        <Button onClick={() => onEdit(login)}>{translateUi("Replace")}</Button>
        <Button variant="destructive" onClick={() => onDelete(login)}>{translateUi("Delete")}</Button>
      </div>
    </article>
  );
}

function LoginEditor({
  login,
  owner,
  onClose,
}: {
  readonly login?: SavedLogin;
  readonly owner: string | null;
  readonly onClose: () => void;
}) {
  useUiTranslation();
  const query = useQueryClient();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string>();
  const form = useAppForm<SavedLoginInput>({
    resolver: zodResolver(savedLoginSchema),
    defaultValues: {
      label: login?.label ?? "",
      allowed_origins: login?.allowed_origins ?? [""],
      username: "",
      password: "",
      totp_secret: "",
      confirm_each_sign_in: login?.confirm_each_sign_in ?? false,
    },
  });
  async function submit(values: SavedLoginInput) {
    setSaving(true);
    setError(undefined);
    try {
      await saveLogin(values, login?.id, owner);
      form.reset();
      await query.invalidateQueries({ queryKey: ["saved-logins"] });
      onClose();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Could not save login");
    } finally {
      values.username = "";
      values.password = "";
      values.totp_secret = "";
      setSaving(false);
    }
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !saving) {
          form.reset();
          onClose();
        }
      }}
    >
      <DialogContent
        className="ph-no-capture"
        data-private="true"
        data-ph-no-capture
      >
        <DialogHeader>
          <DialogTitle>
            {login ? translateUi("Replace saved login") : translateUi("Add saved login")}
          </DialogTitle>
          <DialogDescription>{translateUi("Secrets are write-only.")}{" "}
            {login
              ? translateUi("Re-enter every value to replace this login atomically.")
              : translateUi("Enter them here, never in chat.")}
          </DialogDescription>
        </DialogHeader>
        <Form {...form}>
          <form
            onSubmit={form.handleSubmit(submit)}
            className="space-y-4"
            autoComplete="off"
          >
            <FormField
              control={form.control}
              name="label"
              render={({ field }) => (
                <FormItem>
                  <FormLabel>{translateUi("Label")}</FormLabel>
                  <FormControl>
                    <Input {...field} />
                  </FormControl>
                  <FormMessage />
                </FormItem>
              )}
            />
            <FormField
              control={form.control}
              name="allowed_origins"
              render={({ field }) => (
                <FormItem>
                  <FormLabel>{translateUi("Allowed HTTPS origins (one per line)")}</FormLabel>
                  <FormControl>
                    <Textarea
                      className="min-h-20"
                      value={field.value.join("\n")}
                      onChange={(event) =>
                        field.onChange(event.target.value.split("\n"))
                      }
                    />
                  </FormControl>
                  <FormMessage />
                  {field.value.map((_, index) => {
                    const message =
                      form.formState.errors.allowed_origins?.[index]?.message;
                    return message ? (
                      <p
                        key={index}
                        role="alert"
                        className="text-14 text-destructive"
                      >{translateUi("Line ")}{index + 1}: {message}
                      </p>
                    ) : null;
                  })}
                </FormItem>
              )}
            />
            {(["username", "password", "totp_secret"] as const).map((name) => (
              <FormField
                key={name}
                control={form.control}
                name={name}
                render={({ field }) => (
                  <FormItem>
                    <FormLabel>
                      {name === "username"
                        ? translateUi("Username")
                        : name === "password"
                          ? translateUi("Password (optional)")
                          : translateUi("TOTP secret or otpauth URI (optional)")}
                    </FormLabel>
                    <FormControl>
                      <Input
                        {...field}
                        type={name === "username" ? "text" : "password"}
                        autoComplete={
                          name === "username" ? "off" : "new-password"
                        }
                        spellCheck={false}
                      />
                    </FormControl>
                    <FormMessage />
                  </FormItem>
                )}
              />
            ))}
            <FormField
              control={form.control}
              name="confirm_each_sign_in"
              render={({ field }) => (
                <FormItem className="flex items-center justify-between">
                  <FormLabel>{translateUi("Confirm each sign-in")}</FormLabel>
                  <FormControl>
                    <Switch
                      checked={field.value}
                      onCheckedChange={field.onChange}
                    />
                  </FormControl>
                </FormItem>
              )}
            />
            {error ? (
              <p role="alert" className="text-14 text-destructive">
                {translateUi(error)}
              </p>
            ) : null}
            <DialogFooter>
              <Button
                type="button"
                variant="ghost"
                disabled={saving}
                onClick={() => {
                  form.reset();
                  onClose();
                }}
              >{translateUi("Cancel")}</Button>
              <Button
                type="submit"
                variant="primary"
                isLoading={saving}
                disabled={
                  !form.formState.isDirty ||
                  !form.watch("username") ||
                  !form.watch("label")
                }
              >{translateUi("Save login")}</Button>
            </DialogFooter>
          </form>
        </Form>
      </DialogContent>
    </Dialog>
  );
}
