import path from "node:path";
import { randomUUID } from "node:crypto";
import { fileURLToPath } from "node:url";
import { assertCurrentExport, configFromEnvironment, loadEnvironment, safeFailure, syncBlog } from "./cms-blog-sync.mjs";
import { runCommand } from "./cms-blog-process.mjs";
import { getPublicOrigin } from "./public-origin.mjs";

const frontendRoot = fileURLToPath(new URL("../", import.meta.url));
export async function buildCmsBlogImage({ config, image = "nyxid-cms-blog:local", origin, build = runCommand, root } = {}) {
  if (!/^[a-z0-9][a-z0-9._/-]*(?::[A-Za-z0-9_.-]+)?$/.test(image)) throw new Error("CMS_IMAGE_TAG_INVALID");
  const snapshot = await syncBlog({ ...config, root });
  // These checks run outside Docker's layer cache, including for a fully cached build.
  await build("docker", ["build", "--file", "frontend/Dockerfile", "--tag", image,
    "--build-arg", `CMS_BLOG_BASE_URL=${config.baseUrl}`,
    "--build-arg", `CMS_BLOG_WEBSITE_ID=${config.websiteId}`,
    "--build-arg", `CMS_BLOG_EXPECTED_REVISION=${snapshot.revision}`,
    "--build-arg", `NYXID_PUBLIC_ORIGIN=${origin || getPublicOrigin()}`, "."],
  { cwd: path.dirname(frontendRoot.replace(/\/$/, "")), env: process.env });
  await assertCurrentExport(config, snapshot.revision);
  return { image, revision: snapshot.revision, articleCount: snapshot.articleCount };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    await loadEnvironment();
    console.info(JSON.stringify(await buildCmsBlogImage({ config: configFromEnvironment(), image: process.env.CMS_BLOG_IMAGE_TAG, origin: process.env.NYXID_PUBLIC_ORIGIN })));
  } catch (error) {
    console.error(`CMS image build failed [trace=${randomUUID()}]: ${safeFailure(error)}`); process.exitCode = 1;
  }
}
