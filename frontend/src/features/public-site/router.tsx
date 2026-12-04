import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { websiteRelease } from "../website-a/release-config";
import { useEffect, useLayoutEffect, useState, useRef } from "react";
import type { ComponentType } from "react";
import {
  createRootRoute,
  createRoute,
  createRouter,
  createMemoryHistory,
  Outlet,
  useLoaderData,
  useLocation,
  useMatches,
  useRouter,
} from "@tanstack/react-router";
import {
  PublicSearchContext,
  parsePublicSearch,
  stringifyPublicSearch,
} from "./search";
import { isAssetLoadError, retryAfterAssetError } from "@/lib/chunk-recovery";
import { DocsLayout } from "../docs/docs-layout-view";
import { WebsitePage } from "../website-a/website-page";
import { PublicDocument, parseDoc } from "./public-document";
import { parsePublicPath, publishedRoute } from "./publication";
import { docTabForSlug, docTabLabel } from "../docs/manifest";
import { docPaths } from "./routes";
import { applyMetadata, type PublicMetadata } from "./metadata";
import { blogCatalog, blogMediaPath, type BlogCatalog } from "./blog-catalog";
import { blogCopy } from "./blog-copy";
export interface PublicPayload {
  Page: ComponentType;
  meta: PublicMetadata;
}
export type ReadDoc = (slug: string) => Promise<string>;
export async function loadPublicPage(
  pathname: string,
  readDoc: ReadDoc,
  catalog: BlogCatalog = blogCatalog,
): Promise<PublicPayload> {
  const { route, locale } = parsePublicPath(pathname),
    page = publishedRoute(route);
  if (route === "/blog" || route.startsWith("/blog/")) {
    const article = catalog.find(route, locale);
    if (route === "/blog" || article) {
      const { PublicBlogIndex, PublicBlogArticle } = await import("./blog-pages");
      const alternates = article ? catalog.alternates(article) : [
        { locale: "en" as const, path: "/blog" }, { locale: "zh" as const, path: "/zh/blog" },
      ];
      return {
        Page: article
          ? () => <PublicBlogArticle article={article} websiteId={catalog.snapshot.websiteId} />
          : () => <PublicBlogIndex articles={catalog.list(locale)} locale={locale} websiteId={catalog.snapshot.websiteId} />,
        meta: {
          path: pathname, route, locale, kind: article ? "article" : "blog-index",
          title: article?.title ?? blogCopy[locale].title,
          description: article?.description ?? blogCopy[locale].description,
          translated: alternates.length > 1, alternates,
          indexable: article ? true : catalog.list(locale).length > 0,
          ...(article ? { article: {
            publishedAt: article.publishedAt, updatedAt: article.updatedAt, author: article.author.name,
            ...(article.heroImage ? { image: blogMediaPath(article.heroImage.url, catalog.snapshot.websiteId) } : {}),
          } } : {}),
        },
      };
    }
  }
  if (docPaths.has(pathname)) {
    const slug = pathname.slice(6),
      markdown = slug ? await readDoc(slug) : undefined;
    const parsed = markdown
      ? parseDoc(markdown)
      : {
          title: "NyxID Documentation",
          description:
            "Set up NyxBot, connect an AI client through MCP, manage services in Studio, or make a request with the NyxID CLI.",
        };
    return {
      Page: () => <PublicDocument slug={slug} markdown={markdown} />,
      meta: {
        path: pathname,
        route: pathname,
        locale: "en",
        title: slug
          ? `${parsed.title} · ${docTabLabel(slug)} Docs`
          : parsed.title,
        description: parsed.description,
        translated: false,
        indexable: true,
      },
    };
  }
  const module =
    locale === "zh"
      ? await import("../website-a/generated/zh")
      : await import("../website-a/generated/en");
  // Both home locales share the "light night" design and its interactions.
  const available = Boolean(page?.locales.includes(locale)) && !route.startsWith("/blog/");
  const lightNightHome = route === "/" && available;
  const Page = lightNightHome
    ? (await import("../website-a/nyx-home/nyx-home-page")).default
    : await module.loadPage(available ? route : "/404");
  return {
    Page,
    meta: {
      path: pathname,
      route,
      locale,
      title: lightNightHome
        ? locale === "zh" ? "能办事的 AI 助手" : "The AI assistant that gets it done"
        : (available ? module.titles[route] : module.titles["/404"]) ?? "Page not found",
      description: lightNightHome
        ? locale === "zh"
          ? "NyxBot 是 NyxID 的 AI 助手。在 Telegram、X 或 NyxID 应用里提出请求，按你设定的规则订桌、回复客户、发送晨间简报。"
          : "NyxBot is the AI assistant from NyxID. Ask it on Telegram, X or the NyxID app. It books the table, replies to the customer and sends the morning brief, under rules you set."
        : route.startsWith("/solutions/") &&
            !websiteRelease.solutions[
              route.slice(11) as keyof typeof websiteRelease.solutions
            ]
          ? `${module.descriptions[route]} ${locale === "zh" ? "暂未开放。" : "Not available yet."}`
          : route === "/integrations"
            ? locale === "zh"
              ? "使用自己的账号或凭据，连接应用、AI 提供商与语音服务。"
              : "Connect apps, AI providers and voice services with your own accounts or credentials."
            : (module.descriptions[route] ?? "This page is unavailable."),
      translated: available && (page?.locales.length ?? 0) > 1,
      indexable: available && Boolean(page?.indexable),
    },
  };
}
function Content() {
  const { Page, meta } = useLoaderData({ strict: false }) as PublicPayload;
  const location = useLocation();
  const router = useRouter();
  const navigation = useRef<{ path: string; fresh: boolean } | null>(null);
  useEffect(() => router.history.subscribe(({ location: next, action }) => {
    navigation.current = { path: next.pathname, fresh: action.type === "PUSH" || action.type === "REPLACE" };
  }), [router]);
  useEffect(() => {
    applyMetadata(meta);
    document.documentElement.dataset.publicReady = "v1";
  }, [meta]);
  useLayoutEffect(() => {
    // Wait for the destination body, rather than scrolling the old page while
    // its replacement loads. History restoration remains the router's job.
    if (meta.path !== location.pathname) return;
    const main = document.querySelector<HTMLElement>("main");
    if (!location.hash) {
      if (navigation.current?.fresh && navigation.current.path === meta.path)
        window.scrollTo({ top: 0, left: 0, behavior: "instant" });
      main?.focus({ preventScroll: true });
    }
    navigation.current = null;
  }, [meta.path, location.pathname, location.hash]);
  return <Page key={meta.path} />;
}
function PublicLayout() {
  const location = useLocation();
  const renderedPath = useMatches({ select: matches => {
    const payload = matches[matches.length - 1]?.loaderData as PublicPayload | undefined;
    return payload?.meta.path;
  } });
  const alternates = useMatches({ select: matches => (matches[matches.length - 1]?.loaderData as PublicPayload | undefined)?.meta.alternates });
  return (
    <PublicSearchContext.Provider value={true}>
      {docPaths.has(renderedPath ?? location.pathname) ? (
        <Outlet />
      ) : (
        <WebsitePage renderedPath={renderedPath} alternates={alternates}>
          <Outlet />
        </WebsitePage>
      )}
    </PublicSearchContext.Provider>
  );
}
function PublicError({ error, reset }: { error: unknown; reset: () => void }) {
  useUiTranslation();
  const router = useRouter();
  const location = useLocation();
  const [retrying, setRetrying] = useState(false);
  async function retry() {
    if (isAssetLoadError(error)) {
      retryAfterAssetError();
      return;
    }
    setRetrying(true);
    try {
      await router.invalidate({ sync: true });
      reset();
    } finally {
      setRetrying(false);
    }
  }
  const body = (
    <section className="p-12" role="alert">
      <h1>{translateUi("Page unavailable")}</h1>
      <p>{translateUi("Please retry loading this page.")}</p>
      <button disabled={retrying} onClick={() => void retry()}>
        {translateUi("Retry")}
      </button>
      <a href="/">{translateUi("NyxID home")}</a>
    </section>
  );
  const tab = docTabForSlug(location.pathname.slice(6));
  return docPaths.has(location.pathname) ? (
    <DocsLayout activeTab={tab === "shared" ? "ai" : tab}>{body}</DocsLayout>
  ) : (
    body
  );
}
function PublicPending() {
  useUiTranslation();
  return <p role="status">{translateUi("Loading NyxID…")}</p>;
}
export function publicRouter(
  path?: string,
  readDoc: ReadDoc = async (slug) => {
    const response = await fetch(`/docs/${slug}.md`);
    if (!response.ok)
      throw new Error(`Documentation unavailable (${response.status})`);
    return response.text();
  },
  catalog: BlogCatalog = blogCatalog,
) {
  const root = createRootRoute({ component: PublicLayout });
  const content = createRoute({
    getParentRoute: () => root,
    path: "$",
    loader: ({ location }) => loadPublicPage(location.pathname, readDoc, catalog),
    staleTime: Infinity,
    component: Content,
    pendingComponent: PublicPending,
    errorComponent: PublicError,
  });
  return createRouter({
    routeTree: root.addChildren([content]),
    history: path ? createMemoryHistory({ initialEntries: [path] }) : undefined,
    parseSearch: parsePublicSearch,
    stringifySearch: stringifyPublicSearch,
    defaultPreload: false,
    defaultPendingMs: 10000,
    // SSG must not emit TanStack's self-removing inline restoration script.
    // The browser router still restores client-side history after hydration.
    scrollRestoration: !path,
    scrollRestorationBehavior: "instant",
  });
}
