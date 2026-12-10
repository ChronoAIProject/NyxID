import { ErrorBanner } from "@/components/shared/error-banner";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useRef, useState } from "react";
import { useAuthStore } from "@/stores/auth-store";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import * as DialogPrimitive from "@radix-ui/react-dialog";
import { Check, ChevronRight, KeyRound, Plus, ShieldCheck, X } from "lucide-react";
import { OrgScopeSelect } from "@/components/shared/org-scope-select";
import { AssistantButton } from "@/components/assistant/ui/button";
import {
  ASSISTANT_BOX,
  ASSISTANT_LIST,
  ASSISTANT_ROW_PRESS,
} from "@/components/assistant/ui/surfaces";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
} from "@/components/ui/dialog";
import { LoginEditor } from "@/components/saved-logins/login-editor";
import { SidePanelContent } from "@/components/saved-logins/side-panel-content";
import {
  useSavedLogins,
  useDeleteSavedLogin,
} from "@/hooks/use-saved-logins";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { cn, formatRelativeTime } from "@/lib/utils";
import {
  SAVED_LOGIN_RESIDUAL,
  type SavedLogin,
} from "@/schemas/saved-logins";

/*
 * Saved logins (DESIGN.md "Assistant workspace pages"):
 * one list, the "Keychain". Opening a row shows its details in a side panel
 * whose actions sit in a footer; closing the panel returns focus to the row.
 * Replace and Delete hand over to their own dialogs, which return focus to
 * the row too (or to the heading when the row is gone).
 */

const host = (origin: string) => origin.replace(/^https:\/\//, "");

function initials(label: string) {
  const letters = label
    .split(/\s+/)
    .map((word) => word.match(/[\p{L}\p{N}]/u)?.[0])
    .filter(Boolean);
  return `${letters[0] ?? "?"}${letters[1] ?? ""}`.toUpperCase();
}

function lastUsed(login: SavedLogin, prefix: string) {
  return login.last_used_at
    ? `${prefix} ${formatRelativeTime(login.last_used_at, translateUi)}`
    : translateUi("Never used");
}

function Initials({ label }: { readonly label: string }) {
  return (
    <span aria-hidden className="grid size-10 shrink-0 place-items-center rounded-[11px] bg-lilac-soft type-body-strong text-violet-deep">
      {initials(label)}
    </span>
  );
}

function Tag({ ask = false, children }: { readonly ask?: boolean; readonly children: React.ReactNode }) {
  return (
    <span
      className={cn(
        "inline-flex h-6 items-center gap-[5px] rounded-full px-[9px] whitespace-nowrap type-secondary [&_svg]:size-[13px] [&_svg]:shrink-0",
        ask ? "bg-ask-soft text-ask" : "bg-overlay-strong text-muted-foreground",
      )}
    >
      {children}
    </span>
  );
}

function Field({ label, children }: { readonly label: string; readonly children: React.ReactNode }) {
  return (
    <div className="type-body break-words text-foreground">
      <p className="mb-1 type-secondary-emphasis text-faint">{label}</p>
      {children}
    </div>
  );
}

export function SavedLoginsPage() {
  const actor = useAuthStore((state) => state.user?.id);
  return <SavedLoginsScope key={actor ?? "signed-out"} />;
}

function SavedLoginsScope() {
  useUiTranslation();
  const canCreate = useFeature(FEATURE_FLAG.SAVED_LOGIN_CREATIONS);
  const [owner, setOwner] = useState<string | null>(null);
  const currentOwner = useRef(owner);
  const logins = useSavedLogins(owner);
  const remove = useDeleteSavedLogin();
  const [editing, setEditing] = useState<SavedLogin | "new">();
  const [deleting, setDeleting] = useState<SavedLogin>();
  const [openId, setOpenId] = useState<string>();
  const rows = useRef(new Map<string, HTMLButtonElement>());
  const heading = useRef<HTMLHeadingElement>(null);
  // Set when the panel closes because Replace or Delete opened a dialog:
  // the dialog takes focus, so the panel must not pull it back to the row.
  const handingOff = useRef(false);
  // The last opened row: the panel keeps showing it while it slides shut,
  // and focus returns to it.
  const [lastId, setLastId] = useState<string>();
  const open = logins.data?.find((login) => login.id === openId);
  const shown = open ?? logins.data?.find((login) => login.id === lastId);
  const count = logins.data?.length;
  const empty = !logins.isLoading && !logins.error && count === 0;

  function focusRow(id: string | undefined) {
    requestAnimationFrame(() => {
      const row = id ? rows.current.get(id) : undefined;
      if (row?.isConnected) row.focus();
      else heading.current?.focus();
    });
  }
  function handOff(next: () => void) {
    handingOff.current = true;
    setOpenId(undefined);
    next();
  }

  return (
    <div>
      <div className="mb-4 flex flex-wrap items-start gap-4">
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <h2 ref={heading} tabIndex={-1} className="type-assistant-section text-foreground outline-none">
              {translateUi("Saved logins")}
            </h2>
            {count !== undefined ? (
              <span className="type-meta tabular-nums text-faint">{count.toLocaleString(getFormattingLocale())}</span>
            ) : null}
          </div>
          <p className="mt-1 max-w-[560px] type-body text-muted-foreground">
            {translateUi("Website sign-ins your agents can use. Specialists need your permission first. Open one to see its details.")}
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <div className="w-48">
            <OrgScopeSelect
              value={owner}
              onChange={(next) => {
                if (next === currentOwner.current) return;
                currentOwner.current = next;
                setEditing(undefined);
                setDeleting(undefined);
                setOpenId(undefined);
                setLastId(undefined);
                setOwner(next);
              }}
            />
          </div>
          {!empty ? (
            <AssistantButton disabled={!canCreate} onClick={() => setEditing("new")}>
              <Plus aria-hidden />{translateUi("Add a login")}</AssistantButton>
          ) : null}
        </div>
      </div>
      {!canCreate ? (
        <p className="mb-4 type-body text-muted-foreground">{translateUi("Adding saved logins is currently unavailable.")}</p>
      ) : null}
      {logins.isLoading ? (
        <p role="status" className="type-body text-muted-foreground">{translateUi("Loading saved logins…")}</p>
      ) : null}
      {logins.error || remove.error ? (
        <ErrorBanner message={(logins.error ?? remove.error)?.message ?? translateUi("Saved logins could not be loaded.")} onRetry={logins.error ? () => void logins.refetch() : undefined} />
      ) : null}
      {empty ? (
        <div className={cn(ASSISTANT_BOX, "flex flex-col items-center gap-2 px-6 py-[34px] text-center")}>
          <span aria-hidden className="grid size-11 place-items-center rounded-full bg-lilac-soft text-violet-deep [&_svg]:size-5">
            <KeyRound />
          </span>
          <p className="type-card-title text-foreground">{translateUi("No saved logins in this account.")}</p>
          <p className="max-w-[380px] type-body text-muted-foreground">{translateUi("Save a website sign-in once, like your shop's admin page, and your agents can sign in for you.")}</p>
          <AssistantButton className="mt-2" disabled={!canCreate} onClick={() => setEditing("new")}>
            <Plus aria-hidden />{translateUi("Add a login")}</AssistantButton>
        </div>
      ) : null}
      {count ? (
        <ul className={ASSISTANT_LIST} aria-label={translateUi("Saved logins")}>
          {logins.data?.map((login) => (
            <li key={login.id}>
              <button
                type="button"
                data-saved-login-row=""
                ref={(node) => {
                  if (node) rows.current.set(login.id, node);
                  else rows.current.delete(login.id);
                }}
                onClick={() => {
                  setLastId(login.id);
                  setOpenId(login.id);
                }}
                className={cn(
                  ASSISTANT_ROW_PRESS,
                  "assistant-ui flex w-full cursor-pointer items-center gap-3.5 px-4 py-3 text-left hover:bg-overlay",
                )}
              >
                <Initials label={login.label} />
                <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                  <span title={login.label} className="truncate type-card-title text-foreground">{login.label}</span>
                  <span className="truncate type-meta text-faint">
                    {host(login.allowed_origins[0] ?? "")}
                    {login.allowed_origins.length > 1
                      ? ` ${translateUi("+{{value1}} more", { value1: login.allowed_origins.length - 1 })}`
                      : ""}
                  </span>
                </span>
                <span className="flex shrink-0 items-center gap-2.5">
                  {login.confirm_each_sign_in ? (
                    <Tag ask>
                      <ShieldCheck aria-hidden />{translateUi("Asks you first")}</Tag>
                  ) : null}
                  <span className="w-[120px] text-right type-meta whitespace-nowrap tabular-nums text-faint max-[1179px]:hidden">
                    {lastUsed(login, translateUi("Used"))}
                  </span>
                  <ChevronRight aria-hidden className="size-4 text-faint" />
                </span>
              </button>
            </li>
          ))}
        </ul>
      ) : null}
      <div className="mt-4 flex items-start gap-2.5 rounded-[12px] bg-overlay px-3.5 py-3 type-body text-muted-foreground">
        <KeyRound aria-hidden className="mt-px size-4 shrink-0 text-violet-deep" />
        <div className="space-y-1">
          <p>{translateUi("NyxID keeps these locked. Agents can use them to sign in, but nobody can read a password back, not even you.")}</p>
          <p>{translateUi(SAVED_LOGIN_RESIDUAL)}</p>
        </div>
      </div>
      <DialogPrimitive.Root
        open={Boolean(open)}
        onOpenChange={(next) => {
          if (!next) setOpenId(undefined);
        }}
      >
        <SidePanelContent
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            if (handingOff.current) {
              handingOff.current = false;
              return;
            }
            focusRow(lastId);
          }}
        >
          {shown ? (
            <>
              <div className="flex items-start gap-3 px-[18px] pt-[18px]">
                <Initials label={shown.label} />
                <div className="min-w-0 flex-1">
                  <DialogPrimitive.Title className="line-clamp-4 type-subheading tracking-[-0.01em] break-words text-foreground">
                    {shown.label}
                  </DialogPrimitive.Title>
                  <DialogPrimitive.Description className="type-meta text-faint">
                    {lastUsed(shown, translateUi("Last used"))}
                  </DialogPrimitive.Description>
                </div>
                <DialogPrimitive.Close asChild>
                  <AssistantButton variant="text" size="icon" aria-label={translateUi("Close")} className="rounded-[10px] text-faint">
                    <X aria-hidden />
                  </AssistantButton>
                </DialogPrimitive.Close>
              </div>
              <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-[18px] pt-3.5 pb-[18px]">
                <Field
                  label={
                    shown.allowed_origins.length > 1
                      ? translateUi("Web addresses ({{value1}})", { value1: shown.allowed_origins.length })
                      : translateUi("Web address")
                  }
                >
                  <ul className="space-y-0.5">
                    {shown.allowed_origins.map((origin) => (
                      <li key={origin}>{host(origin)}</li>
                    ))}
                  </ul>
                </Field>
                <Field label={translateUi("Username")}>{shown.username_hint}</Field>
                <Field label={translateUi("Saved")}>
                  <div className="flex flex-wrap gap-1.5">
                    <Tag><Check aria-hidden />{translateUi("Username")}</Tag>
                    {shown.has_password ? <Tag><Check aria-hidden />{translateUi("Password")}</Tag> : null}
                    {shown.has_totp ? <Tag><Check aria-hidden />{translateUi("2-step code")}</Tag> : null}
                  </div>
                </Field>
                <Field label={translateUi("Before each sign-in")}>
                  {shown.confirm_each_sign_in
                    ? translateUi("Asks you first")
                    : translateUi("Signs in without asking")}
                </Field>
              </div>
              <div className="flex flex-wrap gap-2 border-t border-line px-[18px] py-3.5">
                <AssistantButton variant="quiet" onClick={() => handOff(() => setEditing(shown))}>{translateUi("Replace details")}</AssistantButton>
                <AssistantButton
                  variant="deny"
                  onClick={() =>
                    handOff(() => setDeleting(shown))
                  }
                >{translateUi("Delete")}</AssistantButton>
              </div>
            </>
          ) : null}
        </SidePanelContent>
      </DialogPrimitive.Root>
      {editing ? (
        <LoginEditor
          key={editing === "new" ? "new" : editing.id}
          login={editing === "new" ? undefined : editing}
          owner={owner}
          canCreate={canCreate}
          ownerIsCurrent={() => currentOwner.current === owner}
          onClose={() => setEditing(undefined)}
          returnFocus={editing === "new" ? undefined : () => focusRow(editing.id)}
        />
      ) : null}
      <Dialog
        open={Boolean(deleting)}
        onOpenChange={(next) => {
          if (!next) setDeleting(undefined);
        }}
      >
        <DialogContent
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            focusRow(lastId);
          }}
        >
          <DialogHeader>
            <DialogTitle>{translateUi("Delete ")}{deleting?.label}?</DialogTitle>
            <DialogDescription>{translateUi("This removes the saved login and its specialist grants.")}</DialogDescription>
          </DialogHeader>
          {/* Only this login's failure; an older one for another login stays hidden. */}
          {remove.error && remove.variables === deleting?.id ? (
            <p role="alert" className="type-body text-stop">
              {remove.error.message}
            </p>
          ) : null}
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
                    // The error shows in this dialog through remove.error.
                    .catch(() => undefined);
              }}
            >{translateUi("Delete login")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
