import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { FEATURE_FLAG, userHasFeature } from "@/lib/feature-flags";
import { useState, useEffect, useCallback, useRef } from "react";
import { useRouterState, Link } from "@tanstack/react-router";
import {
  LayoutDashboard,
  Cable,
  HardDrive,
  Server,
  Plug,
  Settings,
  BookOpen,
  BookMarked,
  Code,
  Users,
  ShieldCheck,
  Bug,
  Layers,
  WalletCards,
  Coins,
  ReceiptText,
  ClipboardList,
  ChartNoAxesCombined,
  Lock,
  Sparkles,
  Building2,
  Radio,
  KeyRound,
  Bot,
  Ticket,
  Flag,
  PanelLeftClose,
  PanelLeft,
  Circle,
  QrCode,
  Webhook,
} from "lucide-react";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { cn } from "@/lib/utils";
import { useFeature } from "@/hooks/use-feature-flag";
import { useAuthStore } from "@/stores/auth-store";
import { useThemeStore, type SidebarMode } from "@/stores/theme-store";
import { SidebarResizeHandle } from "@/components/layout/sidebar-resize-handle";
import {
  canAdminWrite,
  canManageTools,
  canReadAdminUsage,
  canReadFeatureFlags,
  hasAdminRead,
  isBillingAvailable,
} from "@/types/api";

export const MAIN_NAV = [
  { to: "/dashboard", icon: LayoutDashboard, label: "Dashboard" },
  { to: "/models", icon: Sparkles, label: "Platform Models" },
  { to: "/keys", icon: Cable, label: "AI Services" },
  { to: "/tools", icon: Sparkles, label: "Tools" },
  { to: "/billing", icon: WalletCards, label: "Billing & Usage" },
  { to: "/orgs", icon: Building2, label: "Organizations" },
  { to: "/nodes", icon: HardDrive, label: "Nodes" },
  { to: "/devices/onboard", icon: QrCode, label: "Device Onboard" },
  { to: "/channel-bots", icon: Radio, label: "Channel Bots" },
  { to: "/onboarding/setups", icon: Bot, label: "Bot Setups" },
  { to: "/settings", icon: Settings, label: "Settings" },
  { to: "/settings/consents", icon: KeyRound, label: "Authorized Apps" },
  { to: "/docs", icon: BookOpen, label: "Docs" },
] as const;

export const APPROVALS_NAV = [
  { to: "/approvals/history", icon: ClipboardList, label: "Approval History" },
  { to: "/approvals/grants", icon: Lock, label: "Active Grants" },
] as const;

export const DEVELOPER_NAV = [
  { to: "/developer/apps", icon: Code, label: "Developer Apps" },
  { to: "/triggers", icon: Webhook, label: "Triggers" },
  { to: "/ai-setup", icon: Sparkles, label: "AI Setup" },
  { to: "/integration-guide", icon: BookMarked, label: "Integration Guide" },
] as const;

const ADMIN_USAGE_PATH = "/admin/usage";

export const ADMIN_NAV = [
  { to: "/admin/platform-models", icon: Sparkles, label: "Platform Models" },
  { to: "/admin/platform-bots", icon: Bot, label: "Platform BotFather" },
  { to: "/admin/users", icon: Users, label: "Users" },
  { to: "/admin/invite-codes", icon: Ticket, label: "Invite Codes" },
  { to: "/admin/feature-flags", icon: Flag, label: "Feature Flags" },
  { to: "/admin/assistant/model-policy", icon: Bot, label: "Model policy" },
  { to: "/admin/assistant/system-skills", icon: Bot, label: "Built-in skills" },
  { to: "/admin/assistant/skill-templates", icon: Bot, label: "Learn catalog" },
  { to: "/admin/upload-retention", icon: HardDrive, label: "Upload retention" },
  {
    to: "/admin/platform-credentials",
    icon: KeyRound,
    label: "Platform Credentials",
  },
  { to: "/admin/audit-log", icon: ClipboardList, label: "Audit Log" },
  { to: "/admin/usage", icon: ChartNoAxesCombined, label: "Usage" },
  { to: "/admin/crash-reports", icon: Bug, label: "Crash reports" },
  { to: "/admin/integrity", icon: ShieldCheck, label: "Integrity" },
  { to: "/admin/credits", icon: Coins, label: "Credits" },
  { to: "/admin/billing", icon: ReceiptText, label: "Billing" },
  { to: "/admin/service-accounts", icon: Bot, label: "Service Accounts" },
  { to: "/admin/oauth-clients", icon: KeyRound, label: "OAuth Clients" },
  { to: "/admin/roles", icon: ShieldCheck, label: "Roles" },
  { to: "/admin/groups", icon: Layers, label: "Groups" },
  { to: "/admin/nodes", icon: HardDrive, label: "Node Registry" },
  { to: "/admin/ownership", icon: Server, label: "Ownership transfers" },
  { to: "/services", icon: Server, label: "Services" },
  { to: "/admin/tools", icon: Sparkles, label: "Tools" },
  { to: "/providers", icon: Plug, label: "Providers" },
] as const;

export type NavItemDef = {
  readonly to: string;
  readonly icon: React.ComponentType<{ className?: string }>;
  readonly label: string;
};

export function getVisibleMainNav(
  user: Parameters<typeof isBillingAvailable>[0],
): readonly NavItemDef[] {
  return MAIN_NAV.filter(
    (item) => (item.to !== "/billing" || isBillingAvailable(user)) && (item.to !== "/models" || userHasFeature(user, FEATURE_FLAG.INFERENCE_PLATFORM_MODELS)),
  );
}

/// Admin nav entries permitted by platform roles or scoped capabilities.
export function getVisibleAdminNav(
  user: Parameters<typeof canReadAdminUsage>[0],
): readonly NavItemDef[] {
  if (!hasAdminRead(user)) {
    return ADMIN_NAV.filter(
      (item) =>
        (item.to === ADMIN_USAGE_PATH && canReadAdminUsage(user)) ||
        (item.to === "/admin/tools" && canManageTools(user)) ||
        (item.to === "/admin/feature-flags" && canReadFeatureFlags(user)),
    );
  }
  return ADMIN_NAV.filter((item) => item.to !== "/admin/assistant/model-policy" || (canAdminWrite(user) && userHasFeature(user, FEATURE_FLAG.ASSISTANT_MODEL_POLICY))).filter(
    (item) =>
      ![
        "/admin/platform-credentials",
        "/admin/platform-bots",
        "/admin/ownership",
        "/admin/tools",
        "/admin/upload-retention",
        "/admin/assistant/system-skills",
        "/admin/assistant/skill-templates",
      ].includes(item.to) ||
      canAdminWrite(user) ||
      (item.to === "/admin/tools" && canManageTools(user)),
  );
}

export function isNavActive(
  itemTo: string,
  currentPath: string,
  allItems: readonly NavItemDef[],
): boolean {
  if (itemTo === "/dashboard") return currentPath === "/dashboard";
  const matches =
    currentPath === itemTo || currentPath.startsWith(itemTo + "/");
  if (!matches) return false;
  return !allItems.some(
    (other) =>
      other.to !== itemTo &&
      other.to.length > itemTo.length &&
      (currentPath === other.to || currentPath.startsWith(other.to + "/")),
  );
}

function NavItem({
  item,
  active,
  collapsed,
  onClick,
}: {
  readonly item: NavItemDef;
  readonly active: boolean;
  readonly collapsed: boolean;
  readonly onClick?: () => void;
}) {
  useUiTranslation();
  return (
    <Link
      to={item.to}
      onClick={onClick}
      title={collapsed ? item.label : undefined}
      data-nav-collapsed={collapsed}
      aria-current={active ? "page" : undefined}
      className={cn(
        "shell-nav-item group/nav flex items-center rounded-lg py-2 overflow-hidden",
        "transition-[padding,gap,background-color,color] duration-300 ease-in-out",
        collapsed ? "justify-center px-0 gap-0" : "gap-3 px-3",
        active
          ? "bg-overlay-strong font-medium text-foreground"
          : "text-muted-foreground hover:bg-overlay hover:text-foreground",
      )}
    >
      <item.icon
        className={cn(
          "size-[1.125em] shrink-0",
          active ? "text-nyx-secondary-400" : "text-text-tertiary",
        )}
      />
      <span
        className={cn(
          "min-w-0 flex-1 truncate whitespace-nowrap transition-[opacity,max-width] duration-300 ease-in-out",
          collapsed ? "max-w-0 flex-none opacity-0" : "max-w-full opacity-100",
        )}
      >
        {translateUi(item.label)}
      </span>
    </Link>
  );
}

export function AssistantNavEntry({
  collapsed = false,
  mobile = false,
  onClick,
}: {
  readonly collapsed?: boolean;
  readonly mobile?: boolean;
  readonly onClick?: () => void;
}) {
  useUiTranslation();
  const enabled = useFeature(FEATURE_FLAG.AI_ASSISTANT);

  if (!enabled) return null;

  return (
    <Link
      to="/assistant"
      onClick={onClick}
      title={collapsed ? translateUi("Assistant") : undefined}
      data-nav-collapsed={collapsed}
      className={cn(
        "shell-nav-item group/assistant mb-1.5 flex w-full items-center overflow-hidden rounded-lg border border-nyx-500/30 font-medium text-foreground",
        "transition-[padding,gap,background-color,border-color] duration-300 ease-in-out hover:border-nyx-500/40 hover:bg-overlay",
        mobile ? "gap-3 px-4 py-3" : "py-[7px]",
        !mobile && (collapsed ? "justify-center gap-0 px-0" : "gap-[9px] px-3"),
      )}
    >
      <Sparkles
        className={cn(
          "shrink-0 text-nyx-secondary-400",
          mobile ? "h-[18px] w-[18px]" : "h-[14px] w-[14px]",
        )}
      />
      <span
        className={cn(
          "min-w-0 flex-1 truncate whitespace-nowrap transition-[opacity,max-width] duration-300 ease-in-out",
          collapsed ? "max-w-0 flex-none opacity-0" : "max-w-full opacity-100",
        )}
      >{translateUi("Assistant")}</span>
      <span
        className={cn(
          "ml-auto shrink-0 rounded-md border border-nyx-500/30 bg-nyx-500/15 px-1.5 type-table-header text-nyx-secondary-400",
          collapsed && "hidden",
        )}
      >{translateUi("NEW")}</span>
    </Link>
  );
}

export function Sidebar({
  onNavigate,
  mobile = false,
}: { readonly onNavigate?: () => void; readonly mobile?: boolean } = {}) {
  useUiTranslation();
  const routerState = useRouterState();
  const user = useAuthStore((s) => s.user);
  const currentPath = routerState.location.pathname;
  const mainNav = getVisibleMainNav(user);
  const adminNav = getVisibleAdminNav(user);

  const mode = useThemeStore((s) => s.sidebarMode);
  const setSidebarMode = useThemeStore((s) => s.setSidebarMode);
  const savedWidth = useThemeStore((s) => s.sidebarWidths.dashboard);
  const [previewWidth, setPreviewWidth] = useState<number | null>(null);
  const width = previewWidth ?? savedWidth;
  const [hovered, setHovered] = useState(false);
  const hoverTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const changeMode = useCallback(
    (next: SidebarMode) => {
      setSidebarMode(next);
      setHovered(false);
    },
    [setSidebarMode],
  );

  useEffect(() => {
    return () => {
      if (hoverTimerRef.current) clearTimeout(hoverTimerRef.current);
    };
  }, []);

  const isVisuallyExpanded =
    mobile || mode === "expanded" || (mode === "hover" && hovered);
  const isCollapsed = !isVisuallyExpanded;

  function handleMouseEnter() {
    if (mode !== "hover") return;
    if (hoverTimerRef.current) clearTimeout(hoverTimerRef.current);
    hoverTimerRef.current = setTimeout(() => setHovered(true), 120);
  }

  function handleMouseLeave() {
    if (mode !== "hover") return;
    if (hoverTimerRef.current) clearTimeout(hoverTimerRef.current);
    hoverTimerRef.current = setTimeout(() => setHovered(false), 250);
  }

  const allItems = [...mainNav, ...APPROVALS_NAV, ...DEVELOPER_NAV];

  const sidebarContent = (
    <>
      <nav className="flex-1 overflow-y-auto scrollbar-none px-2 pt-2 pb-4">
        <AssistantNavEntry collapsed={isCollapsed} onClick={onNavigate} />
        <div className="shell-nav-stack">
          {mainNav.map((item) => (
            <NavItem
              key={item.to}
              item={item}
              active={isNavActive(item.to, currentPath, allItems)}
              collapsed={isCollapsed}
              onClick={onNavigate}
            />
          ))}
        </div>

        <div className="flex items-center">
          {isCollapsed ? (
            <div className="mx-auto w-3 border-t border-border/40" />
          ) : (
            <span className="shell-group-label">{translateUi("Approvals")}</span>
          )}
        </div>
        <div className="shell-nav-stack">
          {APPROVALS_NAV.map((item) => (
            <NavItem
              key={item.to}
              item={item}
              active={isNavActive(item.to, currentPath, allItems)}
              collapsed={isCollapsed}
              onClick={onNavigate}
            />
          ))}
        </div>

        <div className="flex items-center">
          {isCollapsed ? (
            <div className="mx-auto w-3 border-t border-border/40" />
          ) : (
            <span className="shell-group-label">{translateUi("Developer")}</span>
          )}
        </div>
        <div className="shell-nav-stack">
          {DEVELOPER_NAV.map((item) => (
            <NavItem
              key={item.to}
              item={item}
              active={isNavActive(item.to, currentPath, allItems)}
              collapsed={isCollapsed}
              onClick={onNavigate}
            />
          ))}
        </div>

        {adminNav.length > 0 && (
          <>
            <div className="flex items-center">
              {isCollapsed ? (
                <div className="mx-auto w-3 border-t border-border/40" />
              ) : (
                <span className="shell-group-label">{translateUi("Admin")}</span>
              )}
            </div>
            <div className="shell-nav-stack">
              {adminNav.map((item) => (
                <NavItem
                  key={item.to}
                  item={item}
                  active={isNavActive(item.to, currentPath, allItems)}
                  collapsed={isCollapsed}
                  onClick={onNavigate}
                />
              ))}
            </div>
          </>
        )}
      </nav>

      {!mobile && (
        <div className="border-t border-border/60 px-2 py-2">
          <Popover>
            <PopoverTrigger asChild>
              <button
                className="flex h-[28px] w-[28px] items-center justify-center rounded-[6px] border border-hairline bg-overlay-strong text-text-tertiary transition-colors duration-200 hover:border-hairline-strong hover:text-foreground"
                title={translateUi("Sidebar control")}
              >
                {isCollapsed ? (
                  <PanelLeft className="h-[14px] w-[14px]" />
                ) : (
                  <PanelLeftClose className="h-[14px] w-[14px]" />
                )}
              </button>
            </PopoverTrigger>
            <PopoverContent
              side="top"
              align="start"
              className="w-[200px] rounded-xl border border-border/50 bg-card p-0 shadow-lg"
              sideOffset={8}
            >
              <div className="px-4 py-2.5 border-b border-border/50">
                <p className="type-card-title text-foreground">{translateUi("Sidebar control")}</p>
              </div>
              <div className="p-1.5">
                <SidebarModeOption
                  label={translateUi("Expanded")}
                  active={mode === "expanded"}
                  onClick={() => changeMode("expanded")}
                />
                <SidebarModeOption
                  label={translateUi("Collapsed")}
                  active={mode === "collapsed"}
                  onClick={() => changeMode("collapsed")}
                />
                <SidebarModeOption
                  label={translateUi("Expand on hover")}
                  active={mode === "hover"}
                  onClick={() => changeMode("hover")}
                />
              </div>
            </PopoverContent>
          </Popover>
        </div>
      )}
    </>
  );

  if (mobile) {
    return (
      <aside className="flex h-full w-[240px] flex-col bg-background overflow-hidden">
        {sidebarContent}
      </aside>
    );
  }

  if (mode === "hover") {
    return (
      <aside
        className="relative h-full w-[52px] shrink-0"
        onMouseEnter={handleMouseEnter}
        onMouseLeave={handleMouseLeave}
      >
        <div
          className={cn(
            "absolute inset-y-0 left-0 z-30 flex flex-col border-r border-border/60 bg-background overflow-hidden",
            "transition-[width,box-shadow] duration-200 ease-out",
            hovered ? "shadow-xl shadow-black/20" : "w-[52px]",
          )}
          style={hovered ? { width } : undefined}
        >
          {sidebarContent}
        </div>
      </aside>
    );
  }

  return (
    <aside
      className={cn(
        "relative flex h-full flex-col border-r border-border/60",
        // No width animation while dragging, so the edge tracks the pointer.
        previewWidth === null && "transition-[width] duration-300 ease-in-out",
        mode === "collapsed" && "w-[52px]",
      )}
      style={mode === "collapsed" ? undefined : { width }}
    >
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
        {sidebarContent}
      </div>
      {mode === "expanded" && (
        <SidebarResizeHandle
          sidebar="dashboard"
          label={translateUi("Resize sidebar")}
          onPreview={setPreviewWidth}
        />
      )}
    </aside>
  );
}

function SidebarModeOption({
  label,
  active,
  onClick,
}: {
  readonly label: string;
  readonly active: boolean;
  readonly onClick: () => void;
}) {
  useUiTranslation();
  return (
    <button
      type="button"
      onClick={onClick}
      className={cn(
        "flex w-full items-center gap-2.5 rounded-lg px-3 py-2 text-15 transition-colors duration-200 hover:bg-overlay-strong",
        active
          ? "text-foreground"
          : "text-muted-foreground hover:text-foreground",
      )}
    >
      <Circle
        className={cn(
          "h-2 w-2 shrink-0",
          active
            ? "fill-nyx-secondary-400 text-nyx-secondary-400"
            : "fill-transparent text-muted-foreground/30",
        )}
      />
      {translateUi(label)}
    </button>
  );
}
