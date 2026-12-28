import { useLayoutEffect, useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { zodResolver } from "@hookform/resolvers/zod";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
} from "@/components/ui/dialog";
import { Form, FormField, FormItem, FormControl, FormDescription, FormLabel, FormMessage, useAppForm } from "@/components/ui/form";
import { createSavedLogin, replaceSavedLogin } from "@/hooks/use-saved-logins";
import { ApiError } from "@/lib/api-client";
import { getAuthRevision } from "@/lib/auth-revision";
import { FEATURE_FLAG, userHasFeature } from "@/lib/feature-flags";
import { useAuthStore } from "@/stores/auth-store";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { SAVED_LOGIN_SETUP_ERROR, savedLoginSchema, type SavedLogin, type SavedLoginInput } from "@/schemas/saved-logins";

export function LoginEditor({
  login,
  owner,
  canCreate,
  ownerIsCurrent,
  onClose,
  returnFocus,
}: {
  readonly login?: SavedLogin;
  readonly owner: string | null;
  readonly canCreate: boolean;
  readonly ownerIsCurrent: () => boolean;
  readonly onClose: () => void;
  /** Where focus goes when the dialog closes; Radix's default otherwise. */
  readonly returnFocus?: () => void;
}) {
  useUiTranslation();
  const query = useQueryClient();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string>();
  const [expired, setExpired] = useState(false);
  const [started, setStarted] = useState(false);
  const requestId = useRef<string>(undefined);
  const pending = useRef(false);
  const active = useRef(false);
  const createBlocked = !login && !canCreate && !started;
  const [actor] = useState(() => useAuthStore.getState().user?.id);
  useLayoutEffect(() => {
    active.current = true;
    return () => { active.current = false; };
  }, []);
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
  function current() {
    return active.current && ownerIsCurrent() &&
      actor === useAuthStore.getState().user?.id;
  }
  function refreshList() {
    return query.invalidateQueries({ queryKey: ["saved-logins", owner], exact: true });
  }
  function dismiss() {
    if (!current() || pending.current) return;
    active.current = false;
    form.reset();
    onClose();
    if (requestId.current) void refreshList();
  }
  async function submit(values: SavedLoginInput) {
    if (!current() || pending.current || expired) return;
    if (!login && !requestId.current &&
      !userHasFeature(useAuthStore.getState().user, FEATURE_FLAG.SAVED_LOGIN_CREATIONS)) return;
    // A profile refresh can change the rollout flag. Retain the form's key
    // while fencing each response against the auth revision at dispatch.
    const revision = getAuthRevision();
    function guard() {
      if (!current() || revision !== getAuthRevision()) {
        throw new Error("Saved login request authority changed");
      }
    }
    pending.current = true;
    setSaving(true);
    setError(undefined);
    try {
      if (login) {
        await replaceSavedLogin(values, login.id, guard);
      } else {
        requestId.current ??= `v1.${Date.now()}.${crypto.randomUUID()}`;
        setStarted(true);
        await createSavedLogin(values, owner, requestId.current, guard);
      }
      guard();
      active.current = false;
      form.reset();
      onClose();
      void refreshList();
    } catch (cause) {
      if (!current()) return;
      if (revision !== getAuthRevision()) {
        setError(login
          ? translateUi("Could not save login")
          : translateUi("The save result could not be confirmed. Retry Save login in this form to recover it."));
        return;
      }
      const code = cause instanceof ApiError ? cause.errorResponse.error : undefined;
      if (cause instanceof ApiError && cause.status === 400 && code === "validation_error" &&
        cause.message === `Validation error: ${SAVED_LOGIN_SETUP_ERROR}`) {
        form.setError("totp_secret", {
          type: "server", message: SAVED_LOGIN_SETUP_ERROR,
        }, { shouldFocus: true });
      } else if (!login && code === "saved_login_create_conflict") {
        setError(translateUi("This attempt already saved a login with different details. Close the form and refresh the list to review it."));
      } else if (!login && code === "saved_login_create_unavailable") {
        setExpired(true);
        setError(translateUi("This save attempt has expired or its login was removed. Close the form and refresh the list before trying again."));
      } else if (!login && (!(cause instanceof ApiError) || cause.status >= 500 || [404, 405].includes(cause.status) || cause.status < 300)) {
        setError(translateUi("The save result could not be confirmed. Retry Save login in this form to recover it."));
      } else {
        // An unexpected response could contain part of the submitted credentials.
        setError(translateUi("Could not save login"));
      }
    } finally {
      values.username = "";
      values.password = "";
      values.totp_secret = "";
      pending.current = false;
      if (current()) setSaving(false);
    }
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) dismiss();
      }}
    >
      <DialogContent
        className="ph-no-capture"
        data-private="true"
        data-ph-no-capture
        onCloseAutoFocus={(event) => {
          if (!returnFocus) return;
          event.preventDefault();
          returnFocus();
        }}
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
                          : translateUi("Two-factor setup key (optional)")}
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
                    {name === "totp_secret" && (
                      <FormDescription>
                        {translateUi("Use the key or otpauth:// address from the site's two-factor setup. Spaces and dashes are fine.")}
                      </FormDescription>
                    )}
                    <FormMessage role="alert" />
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
            {createBlocked ? (
              <p role="status" className="text-14 text-muted-foreground">
                {translateUi("Adding saved logins is currently unavailable.")}
              </p>
            ) : null}
            {error ? (
              <p role="alert" className="text-14 text-destructive">
                {error}
              </p>
            ) : null}
            <DialogFooter>
              <Button
                type="button"
                variant="ghost"
                disabled={saving}
                onClick={dismiss}
              >{translateUi("Cancel")}</Button>
              <Button
                type="submit"
                variant="primary"
                isLoading={saving}
                disabled={
                  createBlocked || expired || !form.formState.isDirty ||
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
