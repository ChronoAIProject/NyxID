import { docPaths } from "@/features/public-site/routes";
import { parsePublicPath, publishedRoute } from "@/features/public-site/publication";

const appRoutes = {
  "/dashboard": "dashboard",
  "/activity": "activity",
  "/assistant": "assistant",
  "/assistant/learn": "assistant_learn",
  "/assistant/plugins": "assistant_plugins",
  "/assistant/approvals": "assistant_approvals",
  "/assistant/automations": "assistant_automations",
  "/assistant/machines": "assistant_machines",
  "/assistant/sandboxes": "assistant_sandboxes",
  "/assistant/sandboxes/$sandboxId": "assistant_sandbox",
  "/assistant/cma-agents/$agentId": "assistant_cma_agent",
  "/keys": "keys",
  "/keys/$keyId": "key",
  "/keys/api-key/$keyId": "api_key",
  "/keys/services/$groupId": "service_group",
  "/tools": "tools",
  "/services": "services",
  "/services/$serviceId": "service",
  "/services/$serviceId/edit": "service_edit",
  "/providers": "providers",
  "/providers/manage": "providers_manage",
  "/providers/$providerId": "provider",
  "/providers/$providerId/edit": "provider_edit",
  "/models": "models",
  "/settings": "settings",
  "/settings/consents": "consents",
  "/developer/apps": "developer_apps",
  "/developer/apps/$clientId": "developer_app",
  "/triggers": "triggers",
  "/nodes": "nodes",
  "/nodes/$nodeId": "node",
  "/billing": "billing",
  "/approvals/history": "approval_history",
  "/approvals/grants": "approval_grants",
  "/channel-bots": "channel_bots",
  "/channel-bots/$botId": "channel_bot",
  "/channel-bots/$botId/conversations/$conversationId": "channel_conversation",
  "/orgs": "orgs",
  "/orgs/$orgId": "org",
  "/guide": "guide",
  "/integration-guide": "integration_guide",
  "/privacy": "privacy",
  "/terms": "terms",
  "/data-deletion": "data_deletion",
} as const;

const publicRoutes = {
  "/": "public_home",
  "/nyxbot": "public_nyxbot",
  "/solutions": "public_solutions",
  "/how-it-works": "public_how_it_works",
  "/security": "public_security",
  "/agents": "public_agents",
  "/pricing": "public_pricing",
  "/integrations": "public_integrations",
  "/blog": "public_blog",
  "/contact": "public_contact",
  "/solutions/restaurant-manager": "public_solutions_restaurant_manager",
  "/solutions/help-desk": "public_solutions_help_desk",
  "/solutions/appointment-booker": "public_solutions_appointment_booker",
  "/solutions/callback-queue": "public_solutions_callback_queue",
  "/solutions/stock-analyst": "public_solutions_stock_analyst",
  "/solutions/news-aggregator": "public_solutions_news_aggregator",
  "/solutions/desk-researcher": "public_solutions_desk_researcher",
  "/solutions/x-lead-catcher": "public_solutions_x_lead_catcher",
  "/solutions/back-office-clerk": "public_solutions_back_office_clerk",
  "/docs": "docs",
} as const;

type AppRoute = (typeof appRoutes)[keyof typeof appRoutes];
type PublicRoute = (typeof publicRoutes)[keyof typeof publicRoutes];

export type WebPageviewRoute =
  | { route: AppRoute }
  | { route: PublicRoute; locale: "en" | "zh" };

export function appPageviewRoute(fullPath: string): WebPageviewRoute | undefined {
  const path = fullPath.replace(/\/$/, "") || "/";
  if (Object.hasOwn(appRoutes, path)) {
    return { route: appRoutes[path as keyof typeof appRoutes] };
  }
}

export function publicPageviewRoute(pathname: string): WebPageviewRoute | undefined {
  if (docPaths.has(pathname)) return { route: "docs", locale: "en" };
  const { route, locale } = parsePublicPath(pathname);
  if (publishedRoute(route)?.locales.includes(locale) && Object.hasOwn(publicRoutes, route)) {
    return { route: publicRoutes[route as keyof typeof publicRoutes], locale };
  }
}
