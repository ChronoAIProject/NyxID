# 官网博客 / Website CMS

官网使用 Chrono CMS 明确批准给网站的版本化公开导出。配置选择个人或组织环境，React 与静态 renderer 使用同一快照。CMS 内部 release 的 `published` 不构成官网公开许可，草稿和旧原型数据不参与生产构建。

The website consumes versioned public exports explicitly approved for a website in Chrono CMS. Configuration selects a personal or organization environment; React and the static renderer use one snapshot. An internally published release is not website publication authority. Drafts and prototype data are excluded from production builds.

## 配置 / Configuration

在 `frontend/` 将 `.env.cms-blog.example` 复制为 `.env.cms-blog.local`。配置不包含 cookie、OAuth token 或 API key。CMS 必须实现 `GET /api/public/websites/{websiteId}/export` 及已批准媒体路由。远端只允许 HTTPS；`CMS_BLOG_ALLOW_LOCAL_HTTP=1` 仅开放本地回环地址。

In `frontend/`, copy `.env.cms-blog.example` to `.env.cms-blog.local`. No cookie, OAuth token or API key belongs in this configuration. CMS must implement `GET /api/public/websites/{websiteId}/export` and approved media routes. Remote sources require HTTPS; `CMS_BLOG_ALLOW_LOCAL_HTTP=1` permits loopback only.

| Variable | 用途 / Purpose |
| --- | --- |
| `CMS_BLOG_BASE_URL` | CMS origin，不含路径或凭据 / CMS origin without a path or credentials |
| `CMS_BLOG_WEBSITE_ID` | CMS 配置的网站目的地 / Configured CMS website destination |
| `CMS_BLOG_EXPECTED_REVISION` | 可选固定导出 SHA-256；镜像和 CI 预览必填 / Optional export pin; required for images and CI previews |
| `NYXID_PUBLIC_ORIGIN` | 构建 canonical、SEO 和 Markdown origin / Build-time canonical, SEO and Markdown origin |
| `PUBLIC_SITE_ORIGIN` | 静态预览 origin，沿用 noindex 预览规则 / Static preview origin with existing noindex behavior |
| `CMS_BLOG_SNAPSHOT_FILE` | 本地已验证快照路径，由 wrapper 设置 / Verified local snapshot path, set by the wrapper |

```bash
cd frontend
npm run dev:cms-blog -- --host 127.0.0.1 --port 4188 --strictPort
npm run build:cms-blog
```

命令先同步真实 CMS，再启动 Vite 或完整生产构建；构建结束后再次验证导出未改变。`sync:cms-blog` 仅同步并返回版本、数量和快照路径。普通 `dev/build` 默认使用跟踪的空快照，使通用 CI 不依赖外部数据；它不替代真实数据验收。

The commands synchronize real CMS content before Vite or a complete production build, then revalidate the export after building. `sync:cms-blog` only synchronizes and reports revision, counts and snapshot path. Ordinary `dev/build` use the tracked empty snapshot to keep general CI independent of external data; that is not live-data acceptance.

## 内容与图片 / Content and media

导出为 `{schemaVersion:1,websiteId,revision,articles}`。文章字段为 `id,slug,locale,translationGroupId,title,description,bodyMarkdown,publishedAt,updatedAt,author.name,heroImage?` 和 `source.{releaseId,revisionId,contentDigest,approvalId}`。`revision` 是移除自身后，递归排序 object keys、保留数组顺序的 JSON SHA-256。`source.contentDigest` 对应 CMS 原始正文；图片地址改写后的正文通过导出 revision 校验。

The export is `{schemaVersion:1,websiteId,revision,articles}`. Article fields are `id,slug,locale,translationGroupId,title,description,bodyMarkdown,publishedAt,updatedAt,author.name,heroImage?` and `source.{releaseId,revisionId,contentDigest,approvalId}`. `revision` hashes the JSON without itself, recursively sorting object keys while preserving array order. `source.contentDigest` identifies original CMS Markdown; the export revision validates media-rewritten Markdown.

同步验证网站、schema、hash、路由、语言和翻译关系。图片只接受同一 CMS origin、同一 website 的 `/api/public/websites/{websiteId}/media/{sha256}.{png|jpg|gif|webp}`，拒绝重定向，校验 MIME、签名及字节 hash。限制为 100 篇、8 MB 导出、单图 5 MB、100 张图片且图片合计 50 MB（十进制字节）。渲染使用本站 `/cms-media/`，不扩大浏览器跨站权限。

Synchronization validates website, schema, hash, routes, locales and translation relationships. Images must use the same CMS origin and website at `/api/public/websites/{websiteId}/media/{sha256}.{png|jpg|gif|webp}`. Redirects are rejected; MIME, signatures and byte hashes are verified. Limits are 100 articles, an 8 MB export, 5 MB per image, 100 images and 50 MB total media (decimal bytes). Rendering uses same-origin `/cms-media/` without expanding browser permissions.

快照和图片一起保存到忽略提交的 `.cms-blog/exports/`，完整校验后原子切换 `current`。构建使用不可变路径，失败保留上一份完整内容；Vite 仅打包当前快照引用的图片。日志只保留错误码及 Trace ID。`.cms-blog/` 和本地环境文件不进入 Git 或默认 Docker context。

Snapshots and media are saved together under ignored `.cms-blog/exports/`; `current` changes atomically after validation. Builds use immutable paths, failures retain the last complete bundle, and Vite packages only referenced media. Logs retain error codes and trace IDs. Local bundles and environment files are excluded from Git and the default Docker context.

## 页面与 SEO / Rendering and SEO

列表位于 `/blog`、`/zh/blog`，详情位于 `/blog/{slug}`、`/zh/blog/{slug}`。列表只显示当前语言获批文章，按发布时间倒序排列。真实 `translationGroupId` 连接同组的已发布译文，允许不同语言使用不同 slug；语言菜单、hreflang 与语言跳转只指向实际译文，不以相同 slug 推断关系。单语言文章只输出自身语言及 x-default，未知或已撤稿路径不生成静态页面并返回 404。应用内导航和直接访问使用同一文章目录与阅读组件。

Lists are served at `/blog` and `/zh/blog`; details use `/blog/{slug}` and `/zh/blog/{slug}`. Each list contains only approved articles in its locale, newest first. Explicit `translationGroupId` values connect published translations, including different slugs. Language controls, hreflang and language redirects point only to actual translations; shared slugs do not imply a relationship. Single-language articles expose their own language and x-default only. Unknown or withdrawn paths have no static page and return 404. App navigation and direct visits use the same catalog and reading components.

文章和非空语言列表可被索引，空列表保持 noindex；预览 origin 沿用全站 noindex 规则。详情输出 canonical、Open Graph article、作者和发布时间，以及 BlogPosting JSON-LD。Markdown mirrors、llms.txt、sitemap 与公开 HTML 从同一份渲染结果产生，构建校验语言链接互指、结构化数据、媒体文件、HTML/Markdown 一致性和原型内容隔离。博客导航与 newsletter 仍遵循既有 release 配置。

Articles and nonempty locale lists are indexable; empty lists retain noindex, and preview origins retain the site-wide noindex policy. Details include canonical URLs, Open Graph article metadata, author and publication dates, and BlogPosting JSON-LD. Markdown mirrors, llms.txt, sitemap and public HTML derive from the same render. Build validation checks reciprocal language links, structured data, media files, HTML/Markdown consistency and prototype-content isolation. Blog navigation and newsletter controls retain their existing release configuration.

正文使用 GFM Markdown，跳过原始 HTML 并执行 sanitization；文章标题为唯一 h1，正文 h1 降为 h2。标题锚点以 `blog-` 为前缀，相同页面的 Markdown fragment 链接同步转换。代码块在 Markdown mirror 中保留语言和内嵌反引号，图片只渲染已同步的网站媒体。

Bodies use GFM Markdown with raw HTML skipped and sanitization applied. The article title is the only h1; body h1 headings become h2. Heading IDs use the `blog-` prefix, and same-page Markdown fragment links are adjusted accordingly. Markdown mirrors preserve fenced-code languages and embedded backticks; images render only synchronized website media.

## 发布与回滚 / Release and rollback

`CMS Blog Preview` workflow 使用仓库变量 `CMS_BLOG_BASE_URL/CMS_BLOG_WEBSITE_ID`，要求输入固定 revision，验证完整构建与 nginx 下的文章、Markdown、图片和真实 404，然后保存公开内容 artifact；不部署、不使用 CMS 凭据。远程私人预览另需访问控制，noindex 不是鉴权。

`CMS Blog Preview` uses repository variables `CMS_BLOG_BASE_URL/CMS_BLOG_WEBSITE_ID`, requires a pinned revision, verifies a complete build and article/Markdown/image/404 behavior through nginx, then saves a public-content artifact. It neither deploys nor uses CMS credentials. Private remote previews additionally require access control; noindex is not authentication.

使用 `npm run build:cms-blog-image` 构建本地镜像，默认 tag 为 `nyxid-cms-blog:local`，可通过 `CMS_BLOG_IMAGE_TAG` 配置。wrapper 在 Docker 缓存之外同步并固定版本，镜像构建结束后再次实时检查。`frontend/Dockerfile` 接受来源三参数，但直接 `docker build` 的缓存产物不构成当前发布许可。正式部署前仍需对固定 revision 执行 `node scripts/cms-blog-sync.mjs --check-current`，再遵循 [DEPLOYMENT.md](DEPLOYMENT.md)。文章变更需要重建 frontend；现有部署 workflow 未设置来源时保留空博客。

Use `npm run build:cms-blog-image` for a local image, tagged `nyxid-cms-blog:local` unless `CMS_BLOG_IMAGE_TAG` is configured. The wrapper synchronizes and pins content outside Docker's cache, then performs a fresh check after the image build. `frontend/Dockerfile` accepts the three source arguments, but a cached direct `docker build` is not current publication authority. Before deploying, run `node scripts/cms-blog-sync.mjs --check-current` with the pinned revision and follow [DEPLOYMENT.md](DEPLOYMENT.md). Article changes require rebuilding the frontend; deployment workflows without source configuration retain the empty blog.

撤稿需部署新快照，移除详情、列表、Markdown、sitemap 和素材引用，并处理托管缓存。CMS 撤稿不能立即删除已部署的静态副本。回滚前必须核对当前公开授权，不能恢复已撤稿内容；可重新构建当前有效内容或空博客。

Withdrawal requires deploying a new snapshot that removes article, listing, Markdown, sitemap and media references, plus handling hosting caches. CMS withdrawal cannot immediately erase deployed static copies. Recheck current publication authority before rollback; never resurrect withdrawn content. Rebuild currently authorized content or an empty blog as a safe fallback.

## 切换组织 / Organization switch

组织部署同一 CMS 版本，配置组织 workspace 和网站目的地，由有权限的组织成员批准文章。官网只更改 CMS origin、website ID、站点 origin 和固定 revision 后重新构建，不修改页面或适配器。修改地址不会迁移个人文章，也不会将个人授权转换成组织授权。

Deploy the same CMS version for the organization, configure its workspace and website destination, and have an authorized organization publisher approve articles. Change only CMS origin, website ID, site origin and pinned revision before rebuilding; pages and adapter code stay unchanged. Changing an address does not migrate personal articles or turn personal approval into organization approval.
