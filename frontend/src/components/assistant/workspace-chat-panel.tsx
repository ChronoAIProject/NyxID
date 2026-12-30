import { useCallback, useLayoutEffect, useRef, useState, type RefObject } from "react";
import { Link, useLocation, useRouter, useSearch } from "@tanstack/react-router";
import { ArrowUpRight, X } from "lucide-react";
import { Sheet, SheetClose, SheetContent, SheetTitle } from "@/components/ui/sheet";
import { fitAssistantViewport } from "@/hooks/use-assistant-viewport";
import { useMediaQuery } from "@/hooks/use-media-query";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { nyxAgentTransport } from "@/lib/assistant/nyxagent-transport";
import { workspaceChatSearch } from "@/lib/assistant/workspace-chat";
import { NyxAgentThread } from "./assistant-chat-page";
import { ChatContentLayout } from "./chat-content-layout";
import { AssistantButton } from "./ui/button";
import { ASSISTANT_PANEL_SCRIM } from "./ui/surfaces";

declare module "@tanstack/react-router" {
  interface HistoryState {
    workspaceChat?: string;
  }
}

const route = "/assistant/workspaces";

export default function WorkspaceChatPanel({ target, opener }: {
  target: string; opener: RefObject<HTMLElement | null>;
}) {
  const { t } = useUiTranslation();
  const router = useRouter();
  const { mock, workspace, item, map } = useSearch({ from: "/assistantLayout/assistant/workspaces" });
  const entry = useLocation({ select: location => location.state });
  const docked = useMediaQuery("(min-width: 1152px)");
  const phone = useMediaQuery("(max-width: 767px)");
  const [sheet, setSheet] = useState<HTMLDivElement | null>(null);
  const flushDraft = useRef<(() => void) | null>(null);
  const origin = useRef(entry.workspaceChat ?? target);
  const search = workspaceChatSearch(target);
  const close = useCallback(() => router.history.back(), [router]);

  useLayoutEffect(() => {
    if (!phone || !sheet) return;
    const reset = fitAssistantViewport(sheet);
    return () => {
      reset();
      // Rotation can switch to a floating sheet without unmounting the dialog.
      sheet.style.removeProperty("height");
      sheet.style.removeProperty("top");
    };
  }, [phone, sheet]);

  // Direct links and navigation beside the panel need a chat-free entry
  // for the current view so Back, Close and Escape all stay on that view.
  useLayoutEffect(() => {
    const { history } = router;
    const { href, state } = history.location;
    if (router.latestLocation.search.chat !== target) return;
    origin.current = state.workspaceChat ?? target;
    if (state.workspaceChat) return;
    const base = router.buildLocation({ to: route, search: previous => ({ ...previous, chat: undefined }) });
    history.replace(base.href, state);
    history.flush();
    history.push(href, { ...state, workspaceChat: target });
  }, [router, entry, target]);

  const selectThread = useCallback((id: string) => {
    // A slow first send may finish after Back or a switch to another agent.
    const current = router.latestLocation;
    if (current.pathname !== route || current.search.chat !== target || id === target) return;
    void router.navigate({
      to: route, search: previous => ({ ...previous, chat: id }),
      state: { workspaceChat: origin.current }, replace: true, resetScroll: false,
    });
  }, [router, target]);

  if (!search) return null;
  return <Sheet open modal={!docked} onOpenChange={open => { if (!open) close(); }}>
    <SheetContent side="panel" showCloseButton={false} overlayClassName={ASSISTANT_PANEL_SCRIM}
      data-retains-account-panels="" aria-describedby={undefined}
      ref={setSheet}
      className="flex flex-col gap-0 overflow-hidden p-0 outline-none max-md:inset-0 max-md:h-dvh max-md:w-full max-md:rounded-none max-md:border-0 max-md:pt-[var(--sat)]"
      onInteractOutside={event => { if (docked) event.preventDefault(); }}
      onCloseAutoFocus={event => {
        event.preventDefault();
        if (router.latestLocation.pathname !== route || router.latestLocation.search.chat) return;
        // The original DOM node may have been replaced by a reload or a live update.
        const findButton = (id: string) => document.querySelector<HTMLElement>(`[data-workspace-chat="${CSS.escape(id)}"]`);
        const agent = nyxAgentTransport.getConversation(origin.current)?.agent;
        const button = opener.current?.isConnected ? opener.current :
          findButton(origin.current) ?? (agent && findButton(`agent:${agent.id}`));
        button?.focus({ preventScroll: true });
      }}>
      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-line px-4 py-2">
        <SheetTitle className="type-card-title">{t("Workspace chat")}</SheetTitle>
        <div className="flex items-center gap-1">
          <AssistantButton variant="text" asChild>
            <Link to="/assistant" search={{ ...search, mock }} onClick={() => flushDraft.current?.()}>
              {t("Open in full page")}<ArrowUpRight aria-hidden />
            </Link>
          </AssistantButton>
          <SheetClose asChild>
            <AssistantButton variant="text" size="icon" aria-label={t("Close chat")}><X aria-hidden /></AssistantButton>
          </SheetClose>
        </div>
      </div>
      <div className="min-h-0 flex-1">
        <ChatContentLayout resizable={false}>
          <NyxAgentThread search={{ ...search, mock }} panel={{
            selectThread, close, flushDraft,
            openWorkspace: workspace ? { workspace, item: map === "team" ? undefined : item } : undefined,
          }} />
        </ChatContentLayout>
      </div>
    </SheetContent>
  </Sheet>;
}
