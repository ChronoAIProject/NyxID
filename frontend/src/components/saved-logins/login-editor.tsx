import { useState } from "react";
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
import { Form, FormField, FormItem, FormControl, FormLabel, FormMessage, useAppForm } from "@/components/ui/form";
import { saveLogin } from "@/hooks/use-saved-logins";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { savedLoginSchema, type SavedLogin, type SavedLoginInput } from "@/schemas/saved-logins";

export function LoginEditor({
  login,
  owner,
  onClose,
  returnFocus,
}: {
  readonly login?: SavedLogin;
  readonly owner: string | null;
  readonly onClose: () => void;
  /** Where focus goes when the dialog closes; Radix's default otherwise. */
  readonly returnFocus?: () => void;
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
