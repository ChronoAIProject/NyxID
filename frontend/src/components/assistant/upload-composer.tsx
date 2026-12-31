import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { loadVoicePanel } from "@/lib/assistant/voice-panel-loader";
import { PreparedMicrophone, microphoneDevice, microphoneError } from "@/lib/microphone-capture";
import { useOnRequest } from "@/lib/assistant/composer-focus";
import { useAssistantDraftStore } from "@/stores/assistant-draft-store";
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ComponentProps,
  type ReactNode,
  type RefObject,
} from "react";
import { FileText, Paperclip, Plus, X } from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/tooltip";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogFooter,
  DialogTitle,
} from "@/components/ui/dialog";
import { ChatComposer } from "@/components/assistant/chat-composer";
import {
  createUploadDraft,
  isSupportedAttachment,
  removeUpload,
  UNSUPPORTED_FORMAT_MESSAGE,
  uploadFile,
  type UploadedMessage,
  type UploadScope,
} from "@/lib/assistant/uploads";
import {
  attachmentKind,
  draftWithoutHandles,
  pastedTextFile,
  resolveAttachmentMentions,
  type AttachmentKind,
} from "@/lib/assistant/attachment-mentions";
import { isAdmittedSendError } from "@/lib/assistant/send-admission";
import type { NyxAgentAttachment } from "@/schemas/assistant-nyxagent";

type Pending = {
  key: string;
  /** What the writer types after `@` to mention this file, e.g. `image-1`. */
  handle: string;
  kind: AttachmentKind;
  /** A long paste's own text, so a saved draft can restore it inline. */
  text?: string;
  name: string;
  size: number;
  preview?: string;
  progress: number;
  error?: string;
  item?: NyxAgentAttachment;
  controller: AbortController;
};
type Props = Omit<ComponentProps<typeof ChatComposer>, "onSend" | "onVoice"> & {
  readonly scope: UploadScope;
  readonly attachmentMenuItems?: ReactNode;
  readonly attachmentTriggerRef?: RefObject<HTMLButtonElement | null>;
  readonly imageWarning?: string;
  readonly onVoiceSettings?: () => void;
  readonly onVoicePrepare?: () => boolean;
  readonly onVoice?: (conversationId: string, preparation?: PreparedMicrophone) => Promise<void>;
  readonly onSend: (text: string, uploads?: UploadedMessage) => Promise<void>;
};

/** Keyed by owner + conversation at the call site: drafts never cross threads. */
export function UploadComposer({ scope, onSend, onVoice, onVoiceSettings, onVoicePrepare, attachmentMenuItems, attachmentTriggerRef, imageWarning, ...props }: Props) {
  useUiTranslation();
  const [files, setFiles] = useState<Pending[]>([]);
  const [notice, setNotice] = useState<string>();
  const [preview, setPreview] = useState<Pending>();
  const attachmentStrip = useRef<HTMLUListElement>(null);
  const revealNewAttachment = useRef(false);
  const [attachmentEdges, setAttachmentEdges] = useState({ left: false, right: false });
  const pending = useRef(new Map<string, Pending>());
  const input = useRef<HTMLInputElement>(null);
  const localAttach = useRef<HTMLButtonElement>(null);
  const attach = attachmentTriggerRef ?? localAttach;
  const uploadQueue = useRef(Promise.resolve());
  const openingVoice = useRef<PreparedMicrophone | null>(null);
  const [preparingVoice, setPreparingVoice] = useState(false);
  const voiceGeneration = useRef(0);
  const scopeId = useRef<Promise<string> | undefined>(undefined);
  const resolved = useRef<UploadScope>(scope);
  const alive = useRef(true);
  const handleCounts = useRef<Record<AttachmentKind, number>>({ image: 0, file: 0, "pasted-text": 0 });
  const locked = props.disabled || props.active || props.sending;
  useEffect(() => {
    alive.current = true;
    const entries = pending.current;
    return () => {
      alive.current = false;
      const preparation = openingVoice.current;
      if (!preparation?.isTransferred) preparation?.close();
      openingVoice.current = null;
      for (const file of entries.values()) {
        file.controller.abort();
        if (file.preview) URL.revokeObjectURL(file.preview);
      }
    };
  }, []);

  useEffect(() => {
    const strip = attachmentStrip.current;
    if (!strip) return;
    if (revealNewAttachment.current) {
      // Scroll only the attachment row, keeping focus and the page in place.
      strip.scrollLeft = strip.scrollWidth;
      revealNewAttachment.current = false;
    }
    const updateEdges = () => {
      const left = strip.scrollLeft > 1;
      const right = strip.scrollWidth - strip.clientWidth - strip.scrollLeft > 1;
      setAttachmentEdges((previous) => previous.left === left && previous.right === right
        ? previous : { left, right });
    };
    updateEdges();
    strip.addEventListener("scroll", updateEdges, { passive: true });
    const observer = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(updateEdges);
    observer?.observe(strip);
    return () => {
      strip.removeEventListener("scroll", updateEdges);
      observer?.disconnect();
    };
  }, [files]);

  function refresh() {
    if (alive.current) setFiles([...pending.current.values()]);
  }
  function discard(key: string) {
    const file = pending.current.get(key);
    if (!file) return;
    pending.current.delete(key);
    file.controller.abort();
    if (file.preview) URL.revokeObjectURL(file.preview);
    if (file.item)
      void removeUpload(resolved.current, file.item.id).catch(() => undefined);
    refresh();
  }
  function remove(key: string) {
    discard(key);
    requestAnimationFrame(() => attach.current?.focus());
  }
  useOnRequest(props.clearRequest, () => {
    cancelVoicePreparation();
    for (const key of [...pending.current.keys()]) discard(key);
    handleCounts.current = { image: 0, file: 0, "pasted-text": 0 };
    setNotice(undefined);
    setPreview(undefined);
  });
  /** Queues `incoming` for upload and returns the handles it was given. */
  function add(incoming: File[], kind?: AttachmentKind, text?: string): string[] {
    if (locked) return [];
    setNotice(undefined);
    const handles: string[] = [];
    for (const file of incoming) {
      if (pending.current.size >= 10) {
        setNotice(
          translateUi("Up to 10 files fit in one message. Send the remaining files in another message."),
        );
        break;
      }
      const fileKind = kind ?? attachmentKind(file);
      handleCounts.current[fileKind] += 1;
      const entry: Pending = {
        key: crypto.randomUUID(),
        handle: `${fileKind === "pasted-text" ? "text" : fileKind}-${String(handleCounts.current[fileKind])}`,
        kind: fileKind,
        ...(text === undefined ? {} : { text }),
        name: file.name,
        size: file.size,
        progress: 0,
        controller: new AbortController(),
      };
      handles.push(entry.handle);
      revealNewAttachment.current = true;
      if (!isSupportedAttachment(file)) {
        entry.error = UNSUPPORTED_FORMAT_MESSAGE;
        pending.current.set(entry.key, entry);
        refresh();
        continue;
      }
      if (
        ["image/png", "image/jpeg", "image/gif", "image/webp"].includes(
          file.type,
        ) &&
        file.size <= 20 * 1024 * 1024
      )
        entry.preview = URL.createObjectURL(file);
      pending.current.set(entry.key, entry);
      refresh();
      uploadQueue.current = uploadQueue.current.then(async () => {
        if (!alive.current || entry.controller.signal.aborted) return;
        try {
          if (!file.size || file.size > 20 * 1024 * 1024)
            throw new Error("Choose a file between 1 byte and 20 MB.");
          scopeId.current ??= scope.id
            ? Promise.resolve(scope.id)
            : createUploadDraft(scope.agentId);
          const id = await scopeId.current;
          resolved.current = { ...scope, id };
          if (!alive.current || entry.controller.signal.aborted) return;
          const item = await uploadFile(
            resolved.current,
            file,
            entry.controller.signal,
            (value) => {
              entry.progress = value;
              refresh();
            },
          );
          if (!alive.current || !pending.current.has(entry.key)) {
            void removeUpload(resolved.current, item.id).catch(() => undefined);
            return;
          }
          entry.item = item;
          entry.progress = 100;
        } catch (error) {
          entry.error =
            error instanceof Error ? error.message : "Upload failed.";
          // A failed draft request can be retried by removing and adding again.
          if (!resolved.current.id) scopeId.current = undefined;
        }
        refresh();
      });
    }
    return handles;
  }
  const getDictationThread = useCallback(async () => {
    scopeId.current ??= scope.id
      ? Promise.resolve(scope.id)
      : createUploadDraft(scope.agentId);
    try {
      const id = await scopeId.current;
      if (!alive.current) throw new Error("Composer closed");
      resolved.current = { kind: scope.kind, agentId: scope.agentId, id };
      return id;
    } catch (error) {
      if (!resolved.current.id) scopeId.current = undefined;
      throw error;
    }
  }, [scope.id, scope.agentId, scope.kind]);
  function cancelVoicePreparation() {
    voiceGeneration.current++;
    if (!openingVoice.current?.isTransferred) openingVoice.current?.close();
    openingVoice.current = null;
    setPreparingVoice(false);
  }
  const voiceAvailable = Boolean(onVoice);
  useEffect(() => {
    if (props.disabled || !voiceAvailable) cancelVoicePreparation();
  }, [props.disabled, voiceAvailable]);
  async function openVoice(configureOnly = false) {
    if (configureOnly && onVoiceSettings) {
      onVoiceSettings();
      return;
    }
    if (openingVoice.current) {
      cancelVoicePreparation();
      return;
    }
    if ((props.voiceActive || configureOnly) && scope.id && onVoice) {
      await onVoice(scope.id);
      return;
    }
    if (
      locked ||
      pending.current.size ||
      scope.kind !== "conversations" ||
      !onVoice
    )
      return;
    if (!configureOnly && onVoicePrepare && !onVoicePrepare()) return;
    void loadVoicePanel().catch(() => {});
    // Permission and AudioContext originate in the actual waveform activation,
    // before lazy loading, draft creation or catalog requests.
    const ticket = ++voiceGeneration.current;
    let preparation: PreparedMicrophone | undefined;
    let granted = false;
    try {
      preparation = configureOnly
        ? undefined
        : new PreparedMicrophone(microphoneDevice(props.ownerUserId ?? ""));
      openingVoice.current = preparation ?? null;
      setPreparingVoice(!configureOnly);
      setNotice(undefined);
      await preparation?.ready;
      granted = true;
      if (
        !alive.current ||
        voiceGeneration.current !== ticket ||
        preparation?.isClosed ||
        openingVoice.current !== (preparation ?? null)
      )
        return;
      scopeId.current ??= scope.id
        ? Promise.resolve(scope.id)
        : createUploadDraft(scope.agentId);
      const id = await scopeId.current;
      if (
        !alive.current ||
        voiceGeneration.current !== ticket ||
        preparation?.isClosed ||
        openingVoice.current !== (preparation ?? null)
      )
        return;
      resolved.current = { ...scope, id };
      if (!scope.id && props.ownerUserId && props.draftKey) {
        const drafts = useAssistantDraftStore.getState();
        if (drafts.ownerUserId === props.ownerUserId)
          drafts.saveDraft(
            props.ownerUserId,
            `conv:${id}`,
            drafts.getDraft(props.draftKey),
          );
      }
      // The page explicitly marks transfer after its live navigation/account fence.
      // Until then (including saved-model awaits), unmount still owns cleanup.
      await onVoice(id, preparation);
    } catch (error) {
      preparation?.close();
      if (!resolved.current.id) scopeId.current = undefined;
      if (alive.current && voiceGeneration.current === ticket)
        setNotice(
          granted
            ? "Voice could not open. Check your source and billing settings, then try again."
            : microphoneError(error),
        );
    } finally {
      if (openingVoice.current === preparation) openingVoice.current = null;
      if (alive.current && voiceGeneration.current === ticket)
        setPreparingVoice(false);
    }
  }
  return (
    <ChatComposer
      {...props}
      voiceActive={props.voiceActive || preparingVoice}
      voiceControls={
        <>
          {preparingVoice && (
            <div
              role="status"
              className="flex items-center justify-between gap-2 pb-2 text-14 text-text-secondary"
            >{translateUi("Allow microphone access…")}<Button
                type="button"
                size="sm"
                variant="ghost"
                onClick={cancelVoicePreparation}
              >{translateUi("Cancel")}</Button>
            </div>
          )}
          {props.voiceControls}
        </>
      }
      dictationThreadId={scope.id}
      onVoice={
        onVoice
          ? (configureOnly) => {
              void openVoice(configureOnly);
            }
          : undefined
      }
      getDictationThread={
        onVoice && scope.kind === "conversations"
          ? getDictationThread
          : undefined
      }
      hasAttachments={files.some((file) => file.item)}
      uploadBlocked={
        files.some((file) => !file.item) ||
        Boolean(props.active && files.length)
      }
      onFiles={(items) => void add(items)}
      // Every chip, failed ones included: a reference goes only when its chip is removed.
      attachmentMentions={files.map((file) => ({
        handle: file.handle,
        label: file.item?.label ?? file.name,
        kind: file.kind,
      }))}
      onLongText={(text) => {
        if (locked || pending.current.size >= 10) return undefined;
        // Keep the descriptive filename separate from its short @text-N handle.
        const file = pastedTextFile(
          text,
          handleCounts.current["pasted-text"] + 1,
        );
        return add([file], "pasted-text", text)[0];
      }}
      draftText={(content) =>
        draftWithoutHandles(
          content,
          [...pending.current.values()].map((file) => ({
            handle: file.handle,
            label: file.item?.label ?? file.name,
            kind: file.kind,
            text: file.text,
          })),
        )
      }
      attachments={
        <div className={files.length || notice ? "mb-2 space-y-2" : undefined}>
          {imageWarning && files.some((file) => file.kind === "image" && !file.error) && (
            <p role="status" className="text-14 text-muted-foreground">{imageWarning}</p>
          )}
          {files.length > 0 && (
            <div className="relative min-w-0">
              <ul
                ref={attachmentStrip}
                aria-label={translateUi("Attachments")}
                tabIndex={0}
                data-scroll-fade=""
                className="assistant-scrollbar flex gap-2 overflow-x-auto overscroll-x-contain py-1 outline-none focus-visible:ring-2 focus-visible:ring-ring rounded-xl"
              >
                {files.map((file) => (
                  <li
                    key={file.key}
                    title={translateUi("{{value1}} · Type @{{value2}} to refer to this file", { value1: file.name, value2: file.handle })}
                    className={`relative flex min-h-[8em] max-w-[75vw] shrink-0 flex-col overflow-hidden rounded-xl border bg-card text-14 ${file.error ? "border-destructive/50" : "border-hairline"} ${file.preview ? "w-[8em]" : "w-[14em]"}`}
                  >
                    {file.preview ? (
                      <button
                        type="button"
                        className="w-full flex-1 bg-muted/30 outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                        aria-label={translateUi("Preview {{value1}}", { value1: file.name })}
                        onClick={() => setPreview(file)}
                      >
                        <img
                          src={file.preview}
                          alt={file.name}
                          className="aspect-square max-h-[8em] w-full object-cover"
                        />
                      </button>
                    ) : (
                      <div className="flex flex-1 flex-col justify-between gap-2 p-3 pr-[calc(1.125em+1em*var(--display-density,1)+var(--spacing)*2)]">
                        {file.kind === "pasted-text" ? (
                          <p className="line-clamp-2 text-12 text-muted-foreground">
                            {file.text}
                          </p>
                        ) : (
                          <FileText
                            aria-hidden="true"
                            className="size-[2em] text-muted-foreground"
                            strokeWidth={1.5}
                          />
                        )}
                        <div className="min-w-0">
                          <p className="truncate font-medium">
                            {file.kind === "pasted-text"
                              ? translateUi("Pasted text")
                              : (file.item?.label ?? file.name)}
                          </p>
                          {!file.error && file.item && (
                            <p className="mt-0.5 text-12 text-muted-foreground">
                              {file.kind === "pasted-text"
                                ? translateUi("TEXT")
                                : file.name.includes(".")
                                  ? file.name.split(".").pop()?.toUpperCase()
                                  : translateUi("FILE")}
                              {" · "}
                              {file.size < 1024
                                ? translateUi("{{size}} B", { size: file.size })
                                : file.size < 1024 * 1024
                                  ? translateUi("{{value1}} KB", { value1: Math.ceil(file.size / 1024) })
                                  : translateUi("{{value1}} MB", { value1: (file.size / (1024 * 1024)).toFixed(1) })}
                            </p>
                          )}
                        </div>
                      </div>
                    )}
                    {file.error ? (
                      <p
                        role="alert"
                        title={file.error}
                        className="line-clamp-2 bg-card/95 px-2 py-1 text-12 text-destructive"
                      >
                        {file.error}
                      </p>
                    ) : (
                      <p
                        role="status"
                        className={
                          file.item
                            ? "sr-only"
                            : "bg-card/95 px-2 py-1 text-12 text-muted-foreground"
                        }
                      >
                        {file.item
                          ? translateUi("Ready")
                          : file.progress >= 99
                            ? translateUi("Checking file…")
                            : translateUi("Uploading {{value1}}%", { value1: file.progress })}
                      </p>
                    )}
                    <button data-icon-button=""
                      type="button"
                      className="absolute right-1 top-1 flex items-center justify-center rounded-full border border-hairline bg-background/95 text-muted-foreground shadow-sm transition-colors hover:bg-muted hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
                      aria-label={translateUi("Remove {{value1}}", { value1: file.name })}
                      onClick={() => remove(file.key)}
                      disabled={props.sending}
                    >
                      <X aria-hidden="true" className="h-3.5 w-3.5" />
                    </button>
                  </li>
                ))}
              </ul>
              <div
                aria-hidden="true"
                data-attachment-fade="left"
                className={`pointer-events-none absolute inset-y-1 left-0 w-12 rounded-l-xl bg-gradient-to-r from-card via-card/80 to-transparent transition-opacity duration-150 ${attachmentEdges.left ? "opacity-100" : "opacity-0"}`}
              />
              <div
                aria-hidden="true"
                data-attachment-fade="right"
                className={`pointer-events-none absolute inset-y-1 right-0 w-12 rounded-r-xl bg-gradient-to-l from-card via-card/80 to-transparent transition-opacity duration-150 ${attachmentEdges.right ? "opacity-100" : "opacity-0"}`}
              />
            </div>
          )}
          {notice && (
            <p role="alert" className="text-14 text-destructive">
              {notice}
            </p>
          )}
          <Dialog
            open={Boolean(preview?.preview)}
            onOpenChange={(open) => {
              if (!open) setPreview(undefined);
            }}
          >
            <DialogContent
              aria-describedby={undefined}
              className="md:max-w-3xl"
            >
              <DialogTitle className="truncate pr-8">
                {preview?.name}
              </DialogTitle>
              {preview?.preview && (
                <img
                  src={preview.preview}
                  alt={preview.name}
                  className="max-h-[70vh] w-full rounded object-contain"
                />
              )}
              <DialogFooter>
                <DialogClose asChild>
                  <Button type="button" variant="secondary">{translateUi("Close preview")}</Button>
                </DialogClose>
              </DialogFooter>
            </DialogContent>
          </Dialog>
        </div>
      }
      attachmentButton={
        <>
          {/* No picker MIME filter: it would hide extensionless text and files
              with unusual browser MIME guesses. `add` applies the same allowlist
              to picker, paste and drop, and the server still sniffs every file. */}
          <input
            ref={input}
            type="file"
            multiple
            className="sr-only"
            tabIndex={-1}
            aria-label={translateUi("Choose attachments")}
            disabled={locked}
            onChange={(event) => {
              void add(Array.from(event.target.files ?? []));
              event.target.value = "";
            }}
          />
          {attachmentMenuItems ? (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button ref={attach} type="button" variant="ghost" size="icon"
                  className="shrink-0 text-muted-foreground [[data-composer-inline]_&]:size-10 [[data-composer-inline]_&]:rounded-full" aria-label={translateUi("Add context")} disabled={locked}>
                  {/* Home's tall composer shows a paperclip; chats keep the plus. */}
                  <Plus aria-hidden className="size-4 [[data-composer-inline]_&]:hidden" />
                  <Paperclip aria-hidden className="hidden size-5 [[data-composer-inline]_&]:block" />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent side="top" align="start" collisionPadding={12} aria-label={translateUi("Add context")}>
                <DropdownMenuItem disabled={files.length >= 10} onSelect={() => input.current?.click()}>
                  <Paperclip aria-hidden className="size-4" />{translateUi("Attach files")}</DropdownMenuItem>
                {attachmentMenuItems}
              </DropdownMenuContent>
            </DropdownMenu>
          ) : <TooltipProvider>
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  className="shrink-0 text-muted-foreground"
                  ref={attach}
                  aria-label={translateUi("Attach files")}
                  disabled={locked || files.length >= 10}
                  onClick={() => input.current?.click()}
                >
                  {/* The chat row's plus (DESIGN.md "Composer"). */}
                  <Plus aria-hidden className="size-4" />
                </Button>
              </TooltipTrigger>
              <TooltipContent className="max-w-64">{translateUi("PNG, JPEG, GIF, WebP, PDF, DOCX, text, Markdown, CSV and JSON. Up to 20 MB each, 10 files per message.")}</TooltipContent>
            </Tooltip>
          </TooltipProvider>}
        </>
      }
      onSend={async (text) => {
        const items = [...pending.current.values()];
        if (items.some((file) => !file.item)) return;
        // The original send may await the entire streamed reply. Detach its
        // files now so text guidance cannot reattach them or be blocked by them.
        for (const file of items) pending.current.delete(file.key);
        refresh();
        try {
          await onSend(
            resolveAttachmentMentions(
              text,
              items.map((file) => ({
                handle: file.handle,
                label: file.item!.label,
                kind: file.kind,
              })),
            ),
            items.length
              ? {
                  attachmentIds: items.map((file) => file.item!.id),
                  attachments: items.map((file) => file.item!),
                  conversationId:
                    scope.kind === "conversations"
                      ? resolved.current.id
                      : undefined,
                }
              : undefined,
          );
        } catch (error) {
          // Admitted uploads are bound to the stored message: never offer them again.
          const admitted = isAdmittedSendError(error);
          for (const file of items) {
            if (alive.current && !admitted) pending.current.set(file.key, file);
            else if (file.preview) URL.revokeObjectURL(file.preview);
          }
          refresh();
          throw error;
        }
        for (const file of items) {
          if (file.preview) URL.revokeObjectURL(file.preview);
        }
      }}
    />
  );
}
