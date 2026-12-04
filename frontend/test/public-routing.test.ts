// @vitest-environment node
import { expect, it } from "vitest";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
// @ts-expect-error Build-only module is intentionally JavaScript.
import { applicationPaths, writeRouting } from "../scripts/public-routing.mjs";
it("derives exact application routes without treating arbitrary namespaces as valid", async () => {
  const paths = applicationPaths(
    await readFile(new URL("../src/router.tsx", import.meta.url), "utf8"),
  );
  expect(paths).toContain("/keys/$keyId");
  expect(paths).toContain("/orgs/$orgId/service-accounts/$saId");
  expect(paths).toContain("/admin/users/$userId");
  expect(paths).not.toContain("/admin/$");
  expect(paths).not.toContain("/settings/$");
  expect(paths).not.toContain("/oauthConsentPreview");
});

it("generates language redirects only to the article's explicit published translations", async () => {
  const dist = await mkdtemp(join(tmpdir(), "nyxid-blog-routing-"));
  try {
    const alternates = [
      { locale: "en", path: "/blog/approved-entry" },
      { locale: "zh", path: "/zh/blog/approved-cn" },
    ];
    await writeRouting(fileURLToPath(new URL("..", import.meta.url)), dist, [
      ...alternates.map((alternate) => ({ ...alternate, translated: true, alternates, file: "body.html", markdown: `${alternate.path}.md` })),
      { path: "/blog/english-only", translated: false, alternates: [{ locale: "en", path: "/blog/english-only" }], file: "single.html", markdown: "/single.md" },
    ]);
    const maps = await readFile(join(dist, "public-routing-maps.conf"), "utf8");
    expect(maps).toContain('"/blog/approved-entry:zh" "/zh/blog/approved-cn"');
    expect(maps).toContain('"/zh/blog/approved-cn/:en" "/blog/approved-entry"');
    expect(maps).not.toContain('"/zh/blog/approved-entry"');
    expect(maps).not.toContain('"/zh/blog/english-only"');
  } finally {
    await rm(dist, { recursive: true, force: true });
  }
});
