/// <reference types="vitest/config" />
import { defineConfig, type Plugin } from "vite"
import react from "@vitejs/plugin-react"
import tailwindcss from "@tailwindcss/vite"
import path from "path"
import fs from "node:fs"
import { buildArtifactId } from "./scripts/crash-build-identity.mjs"
import https from "node:https"
import { allDocPages } from "./src/features/docs/manifest"
import { routingPreview } from "./dev/routing-preview"
import { multilingualPreview } from "./dev/multilingual-preview"
import { templateSignInPreview } from "./dev/template-sign-in-preview"
import { machineSeccomp } from "./scripts/machine-seccomp"
import { buildVersion } from "./scripts/build-version"
import { appEntryHint } from "./scripts/app-entry-hint"
import { buildLegalMarkdown, buildRobots, getPublicOrigin } from "./scripts/public-origin.mjs"
import { cmsBlogMedia, cmsBlogSnapshot } from "./scripts/cms-blog-vite"

const backendUrl = process.env.BACKEND_URL || "http://localhost:3001"

// Match the production document header before Vite injects its asset requests.
function telegramClaimReferrer(): Plugin {
  return {
    name: "telegram-claim-referrer",
    configureServer(server) {
      server.middlewares.use((req, res, next) => {
        const url = new URL(req.url ?? "/", "http://localhost")
        if (url.searchParams.has("claim") || url.pathname === "/onboarding/link")
          res.setHeader("Referrer-Policy", "no-referrer")
        next()
      })
    },
  }
}

// Backend CSRF middleware compares the request Origin against FRONTEND_URL.
// When multiple worktrees run in parallel, Vite may pick a port other than
// 3000 and the real Origin won't match — logout (and any other unsafe
// cookie-auth POST) then 403s. Rewrite Origin/Referer at the proxy so the
// backend always sees the expected dev origin.
const expectedOrigin = process.env.FRONTEND_URL || "http://localhost:3000"

function originRewrite(req: import("http").IncomingMessage) {
  if (req.headers.origin) {
    req.headers.origin = expectedOrigin
  }
  if (req.headers.referer) {
    req.headers.referer = `${expectedOrigin}/`
  }
}

/** Strip Secure / Domain from Set-Cookie so cookies work on http://localhost */
function cookieRewrite(proxyRes: import("http").IncomingMessage) {
  const sc = proxyRes.headers["set-cookie"]
  if (!sc) return
  proxyRes.headers["set-cookie"] = sc.map((c) =>
    c
      .replace(/;\s*Secure/gi, "")
      .replace(/;\s*Domain=[^;]*/gi, "")
      .replace(/;\s*SameSite=None/gi, "; SameSite=Lax"),
  )
}

const proxyTarget = {
  target: backendUrl,
  changeOrigin: true,
  ws: true,
  // Vite's proxy sets agent=false, so an environment proxy needs an explicit agent.
  agent: process.env.NODE_USE_ENV_PROXY === "1" && backendUrl.startsWith("https:")
    ? new https.Agent({ proxyEnv: process.env })
    : undefined,
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  configure: (proxy: any) => {
    // Proxy agents can send headers before proxyReq; rewrite before request creation.
    proxy.on("start", originRewrite)
    proxy.on("proxyReqWs", (request: import("http").ClientRequest, incoming: import("http").IncomingMessage) => {
      if (incoming.headers.origin) request.setHeader("Origin", expectedOrigin)
    })
    proxy.on("proxyRes", cookieRewrite)
  },
}

const apiProxy = {
  "/api": proxyTarget,
  "^/oauth/": proxyTarget,
  "/mcp": proxyTarget,
  "/.well-known": proxyTarget,
  "/health": proxyTarget,
}

// ── Docs content sync + publish-gate lint ──
// Single source of truth for the public docs site is markdown under
// `/docs/site/**`. This plugin mirrors it (markdown + sibling images) into
// `frontend/public/docs/` so it ships as static assets the docs routes
// `fetch()` at runtime — the same copy-to-public pattern `public/legal/`
// already uses. It also emits `search-index.json` for the in-docs search and
// `public/sitemap.xml` for crawlers, then runs the publish gate: the manifest
// is the only thing that makes a page navigable, so every manifest entry must
// resolve to a real file, every published file must be manifested, and every
// internal `/docs/...` link must point at a manifested slug. A failure aborts
// `vite build`; in dev it logs a warning so authoring isn't blocked.
// Generated output (public/docs, public/sitemap.xml) is gitignored; edit the
// source in `/docs/site/**`.
interface DocSearchEntry {
  source: string
  title: string
  description: string
  headings: string[]
}

interface DocFile {
  slug: string
  raw: string
}

function docsSync(): Plugin {
  const srcDir = path.resolve(__dirname, "../docs/site")
  const outDir = path.resolve(__dirname, "public/docs")
  let isBuild = false
  let outputDir = ""

  const parseMeta = (raw: string) => {
    const front = raw.match(/^---\n([\s\S]*?)\n---/)?.[1] ?? ""
    const title = front.match(/title:\s*"?(.+?)"?\s*$/m)?.[1]?.trim() ?? ""
    const description = front.match(/description:\s*"?(.+?)"?\s*$/m)?.[1]?.trim() ?? ""
    const headings = Array.from(
      raw.matchAll(/^##\s+(.+)$/gm),
      (m) => (m[1] ?? "").trim(),
    ).filter(Boolean)
    return { title, description, headings }
  }

  // Mirror /docs/site/** -> public/docs/**, emit the search index + sitemap, and
  // return the markdown files (slug + raw body) for the publish-gate lint.
  const sync = (): DocFile[] => {
    if (!fs.existsSync(srcDir)) return []
    fs.rmSync(outDir, { recursive: true, force: true })
    fs.mkdirSync(outDir, { recursive: true })
    const index: DocSearchEntry[] = []
    const docs: DocFile[] = []
    // Only the explicit documentation manifest is publishable. Private siblings
    // and future drafts never enter public/docs or search output.
    for (const page of allDocPages()) {
      const rel = `${page.slug}.md`
      const abs = path.join(srcDir, rel)
      if (!fs.existsSync(abs)) throw new Error(`Missing published docs: ${rel}`)
      const raw = fs.readFileSync(abs, "utf8")
      const out = path.join(outDir, rel)
      fs.mkdirSync(path.dirname(out), { recursive: true })
      fs.copyFileSync(abs, out)
      index.push({ source: rel, ...parseMeta(raw) })
      docs.push({ slug: page.slug, raw })
      // Copy only referenced local image assets under docs/site, with a root fence.
      for (const match of raw.matchAll(/!\[[^\]]*\]\(([^)\s]+)\)/g)) {
        const image = match[1]!
        if (/^(https?:|data:)/.test(image)) continue
        const relative = image.startsWith("/docs/") ? image.slice(6) : path.relative(srcDir,path.resolve(path.dirname(abs),image))
        const input = path.resolve(srcDir,relative)
        if (!input.startsWith(srcDir + path.sep) || !/\.(png|svg|webp|jpe?g|gif)$/.test(input)) throw new Error(`Invalid doc image: ${image}`)
        fs.mkdirSync(path.dirname(path.join(outDir,relative)),{recursive:true})
        fs.copyFileSync(input,path.join(outDir,relative))
      }
    }
    fs.writeFileSync(path.join(outDir, "search-index.json"), JSON.stringify(index))
    return docs
  }

  // Publish gate. Returns human-readable problems; empty array means clean.
  const lint = (docs: DocFile[]): string[] => {
    const errors: string[] = []
    const manifestSlugs = new Set<string>()
    for (const p of allDocPages()) {
      if (manifestSlugs.has(p.slug)) errors.push(`duplicate slug in manifest: ${p.slug}`)
      manifestSlugs.add(p.slug)
    }
    const fileSlugs = new Set(docs.map((d) => d.slug))
    for (const slug of manifestSlugs) {
      if (!fileSlugs.has(slug)) errors.push(`manifest references a missing file: docs/site/${slug}.md`)
    }
    for (const slug of fileSlugs) {
      if (!manifestSlugs.has(slug)) {
        errors.push(`unmanifested doc would publish unlinked: docs/site/${slug}.md`)
      }
    }
    // Scan body links. Internal `/docs/...` links must resolve to a manifested
    // slug; relative links are banned (they break at runtime and can leak
    // private `/docs` spec paths). The `(?<!!)` skips image embeds `![](src)`.
    for (const { slug, raw } of docs) {
      for (const m of raw.matchAll(/(?<!!)\[[^\]]*\]\(([^)\s]+)/g)) {
        const href = (m[1] ?? "").trim()
        if (!href || /^(https?:|mailto:|tel:|#)/.test(href)) continue
        const target = (href.split("#")[0] ?? href).replace(/\/+$/, "")
        if (target.startsWith("/docs/")) {
          if (!manifestSlugs.has(target.slice("/docs/".length))) {
            errors.push(`dead docs link in ${slug}.md: ${href}`)
          }
        } else if (!target.startsWith("/")) {
          errors.push(`relative link in ${slug}.md (use an absolute /docs/<slug>): ${href}`)
        }
        // Other absolute app links (e.g. /keys, /ai-setup) are allowed as-is.
      }
    }
    return errors
  }

  return {
    name: "nyxid-docs-sync",
    configResolved(config) {
      isBuild = config.command === "build"
      outputDir = path.resolve(config.root, config.build.outDir)
      // Vite snapshots publicDir before buildStart when serving a fresh checkout.
      if (!isBuild) {
        const errors = lint(sync())
        if (errors.length) config.logger.warn(`[docs] publish-gate lint:\n  - ${errors.join("\n  - ")}`)
      }
    },
    writeBundle() {
      if (!isBuild) return
      const robotsPath = path.join(outputDir, "robots.txt")
      if (fs.existsSync(robotsPath)) {
        fs.writeFileSync(
          robotsPath,
          buildRobots(fs.readFileSync(robotsPath, "utf8"), process.env),
        )
      }
      const termsPath = path.join(outputDir, "legal/terms.md")
      if (fs.existsSync(termsPath)) {
        fs.writeFileSync(
          termsPath,
          buildLegalMarkdown(fs.readFileSync(termsPath, "utf8"), process.env),
        )
      }
    },
    buildStart() {
      if (!isBuild) return
      const errors = lint(sync())
      if (!errors.length) return
      const msg = `docs publish-gate lint failed:\n  - ${errors.join("\n  - ")}`
      this.error(msg)
    },
    configureServer(server) {
      server.watcher.add(srcDir)
      server.watcher.on("all", (_event, file) => {
        if (typeof file !== "string" || !file.startsWith(srcDir)) return
        const errors = lint(sync())
        if (errors.length) {
          server.config.logger.warn(`[docs] publish-gate lint:\n  - ${errors.join("\n  - ")}`)
        }
      })
    },
  }
}

// Build identity for the asset-load recovery guard (`src/lib/chunk-recovery.ts`).
// It only has to change on every production build: the guard stores the build it
// already reloaded for, so a reload landing on a NEW build re-arms the one-shot
// reload, while a reload landing on the SAME build stops instead of looping.
// `SOURCE_COMMIT` lets a build pipeline pin it to a commit; otherwise the config
// evaluation time is enough, since a new evaluation means a new build.
const SOURCE_COMMIT = process.env.SOURCE_COMMIT || process.env.NYXID_GIT_HASH || null
const BUILD_ID = SOURCE_COMMIT || Date.now().toString(36)
const ARTIFACT_ID = buildArtifactId(process.env.CRASH_ARTIFACT_ID)
const APP_VERSION = JSON.parse(fs.readFileSync(path.resolve(__dirname, "package.json"), "utf8")).version as string

export default defineConfig({
  plugins: [
    cmsBlogMedia(__dirname),
    appEntryHint(__dirname),
    ...(process.env.NYXID_TEMPLATE_PREVIEW === "1" ? [templateSignInPreview()] : []),
    ...(process.env.NYXID_MULTILINGUAL_PREVIEW === "1" ? [multilingualPreview()] : []),
    ...(process.env.NYXID_ROUTING_PREVIEW === "1" ? [routingPreview(backendUrl, expectedOrigin)] : []),
    telegramClaimReferrer(), react(), tailwindcss(), docsSync(), machineSeccomp(__dirname),
    buildVersion(BUILD_ID, SOURCE_COMMIT),
    { name: "crash-build-identity", generateBundle() { this.emitFile({ type: "asset", fileName: "crash-build.json", source: JSON.stringify({ artifact_id: ARTIFACT_ID, app_version: APP_VERSION, app_build: BUILD_ID }) }); } },
  ],
  define: {
    __BUILD_ID__: JSON.stringify(BUILD_ID),
    __NYXID_PUBLIC_ORIGIN__: JSON.stringify(getPublicOrigin()),
    __BUILD_ARTIFACT_ID__: JSON.stringify(ARTIFACT_ID),
    __APP_VERSION__: JSON.stringify(APP_VERSION),
    "import.meta.env.VITE_ROUTING_PREVIEW": JSON.stringify(process.env.NYXID_ROUTING_PREVIEW === "1" ? "1" : "0"),
  },
  resolve: {
    alias: [
      { find: "@cms-blog-snapshot", replacement: cmsBlogSnapshot(__dirname) },
      { find: /^zod$/, replacement: path.resolve(__dirname, "./src/lib/zod-csp.ts") },
      { find: "@", replacement: path.resolve(__dirname, "./src") },
    ],
  },
  build: {
    // Static public HTML must link its styles before the browser paints the body.
    manifest: true,
    sourcemap: "hidden",
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (id.includes("node_modules/react-dom") || id.includes("node_modules/react/")) {
            return "vendor-react"
          }
          if (id.includes("node_modules/@tanstack/react-router")) {
            return "vendor-router"
          }
          if (id.includes("node_modules/@tanstack/react-query")) {
            return "vendor-query"
          }
          if (id.includes("node_modules/@radix-ui/")) {
            return "vendor-radix"
          }
        },
      },
    },
  },
  server: {
    port: 3000,
    proxy: apiProxy,
  },
  preview: {
    port: 3000,
    proxy: apiProxy,
  },
  appType: "spa",
  test: {
    globals: true,
    environment: "happy-dom",
    setupFiles: ["./src/test-setup.ts"],
    include: ["src/**/*.test.{ts,tsx}", "test/**/*.test.{ts,tsx}"],
    coverage: {
      // CI coverage gate (issue #785). `npm run test:coverage` (vitest run
      // --coverage) enforces the line threshold below and fails the run if FE
      // line coverage drops under it. The CI workflow (.github/workflows/ci.yml
      // → "Coverage (Frontend)") also publishes the summary, uploads the report
      // as an artifact, and feeds the per-component PR-comment delta.
      //
      // Run locally with `npm run test:coverage` and read per-file line % from
      // the text table.
      //
      // Ratchet plan (W21 coverage push, issues #782-#787): raise FE lines to
      // 30% by quarter end as those issues land. Keep this number and the CI
      // PR-comment baseline in sync; bump only — never lower to force a pass.
      provider: "v8",
      // `json-summary` feeds the CI delta comment + threshold gate; `lcov` is
      // the artifact + Codecov-compatible format; `text`/`html` are for humans.
      reporter: ["text", "json-summary", "json", "html", "lcov"],
      reportsDirectory: "./coverage",
      // Fail the run (and therefore CI) when line coverage drops below the
      // enforced gate. Mirrors `cargo llvm-cov --fail-under-lines` for Rust.
      thresholds: {
        lines: 15,
      },
      include: ["src/**/*.{ts,tsx}"],
      exclude: [
        "src/**/*.test.{ts,tsx}",
        "src/**/*.d.ts",
        // Entry points / framework wiring with no branching logic to test.
        "src/main.tsx",
        "src/router.tsx",
        "src/wizard-entry.tsx",
        "src/test-setup.ts",
        // Vendored shadcn/Radix primitives — owned upstream, not our logic.
        "src/components/ui/**",
        "src/types/**",
        // Hand-drawn SVG empty-state icons — presentational, like ui/.
        "src/components/icons/empty-state/**",
        // Marketing landing surface (incl. animation hooks) — presentational.
        "src/features/landing/**",
        // Blog feature: presentational components, fixtures, and types. The
        // one pure helper (utils.ts → estimateReadingMinutes) is kept in and
        // tested; everything else here is markdown rendering / mock content.
        "src/features/blog/**/*.tsx",
        "src/features/blog/mock-data.ts",
        "src/features/blog/mock-api.ts",
        "src/features/blog/types.ts",
        // Lazy route loaders — framework wiring with no branching (cf. router.tsx).
        "src/pages/lazy.ts",
        // Static config / fixtures / type-only modules — no branching logic.
        "src/lib/mock-data.ts",
        "src/lib/navigation.ts",
        "src/lib/telemetry-schema.ts",
        // Static legal / redirect stub pages — no branching logic.
        "src/pages/privacy.tsx",
        "src/pages/terms.tsx",
        "src/pages/data-deletion.tsx",
        "src/pages/connections.tsx",
        "src/pages/services.tsx",
        "src/pages/providers-layout.tsx",
        "src/pages/_legal-document-page.tsx",
      ],
    },
  },
})
