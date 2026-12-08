import assert from "node:assert/strict";
import fs from "node:fs/promises";
import path from "node:path";
import { createHash } from "node:crypto";

const weights = {
  "Mona Sans": ["400", "500", "600", "700"],
  "Host Grotesk": ["300 800"],
  "JetBrains Mono": ["400", "500"],
  "Noto Sans SC": ["400", "500", "700"],
};
const sha = (bytes) => createHash("sha256").update(bytes).digest("hex");
const unquote = (s) => s.trim().replace(/^(['"])(.*)\1$/, "$2");

// Compare coverage, allowing lossless CSS minification of hex/wildcard ranges.
export function unicodeCoverage(value) {
  const ranges = value.split(",").map((token) => {
    const match = /^U\+([0-9a-f?]+)(?:-([0-9a-f]+))?$/i.exec(token.trim());
    assert.ok(match, `Invalid Unicode range: ${token}`);
    const lo = parseInt(match[1].replaceAll("?", "0"), 16);
    const hi = parseInt(match[2] ?? match[1].replaceAll("?", "f"), 16);
    assert.ok(lo <= hi && hi <= 0x10ffff, `Invalid Unicode bounds: ${token}`);
    return [lo, hi];
  }).sort((a, b) => a[0] - b[0]);
  const merged = [];
  for (const [lo, hi] of ranges) {
    const last = merged.at(-1);
    if (last && lo <= last[1] + 1) last[1] = Math.max(last[1], hi);
    else merged.push([lo, hi]);
  }
  return merged;
}

export function parseFontFaces(css) {
  return [...css.replace(/\/\*[\s\S]*?\*\//g, "").matchAll(/@font-face\s*\{([^}]+)\}/gi)].map((match) => {
    const entries = [...match[1].matchAll(/([\w-]+)\s*:\s*([^;]+)(?:;|$)/g)]
      .map(([, k, v]) => [k.toLowerCase(), v.trim()]);
    assert.equal(new Set(entries.map(([k]) => k)).size, entries.length, "Duplicate font descriptor");
    const d = Object.fromEntries(entries);
    const source = /^url\(\s*(['"]?)(.*?)\1\s*\)\s*format\(\s*(['"]?)woff2\3\s*\)$/i.exec(d.src ?? "");
    assert.ok(source, `Expected one WOFF2 source: ${d.src}`);
    return {
      family: unquote(d["font-family"]), style: d["font-style"] ?? "normal",
      weight: (d["font-weight"] ?? "400").replace(/^normal$/, "400").replace(/^bold$/, "700").replace(/\s+/g, " "),
      stretch: (d["font-stretch"] ?? "normal").replace(/^normal$/, "100%"),
      display: d["font-display"], unicode_range: d["unicode-range"], source: source[2],
    };
  });
}

const key = (f) => JSON.stringify([f.family, f.style, f.weight, f.stretch, f.display,
  unicodeCoverage(f.unicode_range), f.source]);

export function verifyFaceParity(actual, expected, label) {
  assert.deepEqual(actual.map(key).sort(), expected.map(key).sort(), `${label}: font face/range multiset mismatch`);
}

export function rejectRemoteFonts(text, label) {
  assert.ok(!/fonts\.(?:googleapis|gstatic)\.com/i.test(text), `${label}: external font reference`);
  assert.ok(!/@import\s+(?:url\(\s*)?["']?https?:/i.test(text), `${label}: remote CSS import`);
}

async function files(dir) {
  const found = [];
  for (const entry of await fs.readdir(dir, { withFileTypes: true })) {
    const file = path.join(dir, entry.name);
    assert.ok(!entry.isSymbolicLink(), `Unexpected font/build symlink: ${file}`);
    if (entry.isDirectory()) found.push(...await files(file));
    else found.push(file);
  }
  return found;
}

function fontPath(root, relative) {
  assert.ok(/^[a-zA-Z0-9][a-zA-Z0-9/_.-]*$/.test(relative) && !relative.split("/").includes(".."), "Invalid font receipt path");
  return path.join(root, relative);
}

async function verifyReceiptFile(root, item, woff2 = false) {
  const bytes = await fs.readFile(fontPath(root, item.file));
  assert.equal(bytes.length, item.bytes, `${item.file}: size mismatch`);
  assert.equal(sha(bytes), item.sha256, `${item.file}: digest mismatch`);
  if (woff2) assert.equal(bytes.subarray(0, 4).toString(), "wOF2", `${item.file}: not WOFF2`);
}

export async function verifyFontSources(root) {
  const dir = path.join(root, "public/fonts");
  const manifest = JSON.parse(await fs.readFile(path.join(dir, "manifest.json"), "utf8"));
  assert.equal(manifest.schema, 1);
  assert.equal(new Set(manifest.assets.map((a) => a.file)).size, manifest.assets.length, "Duplicate asset path");
  assert.equal(new Set(manifest.assets.map((a) => a.sha256)).size, manifest.assets.length, "Font digests must be deduplicated");
  const sources = new Map();
  for (const asset of manifest.assets) {
    assert.ok(asset.file.endsWith(".woff2"));
    await verifyReceiptFile(dir, asset, true);
    for (const url of asset.source_urls) {
      assert.equal(new URL(url).origin, "https://fonts.gstatic.com");
      assert.ok(!sources.has(url), `Duplicate source URL: ${url}`);
      sources.set(url, asset.file);
    }
  }
  const expected = new Map(), used = new Set();
  assert.deepEqual(manifest.responses.map((r) => r.id).sort(), ["app", "public"]);
  for (const response of manifest.responses) {
    assert.equal(new URL(response.url).origin, "https://fonts.googleapis.com");
    assert.equal(new URL(response.url).pathname, "/css2");
    assert.ok(!new URL(response.url).searchParams.has("text"), "Text-limited font acquisition is forbidden");
    await verifyReceiptFile(dir, response);
    const raw = parseFontFaces(await fs.readFile(fontPath(dir, response.file), "utf8"));
    verifyFaceParity(response.faces.map((f) => ({ ...f, stretch: f.stretch.replace(/^normal$/, "100%"), source: f.source_url })), raw, `${response.id} receipt`);
    for (const face of raw) {
      assert.equal(face.style, "normal");
      assert.equal(face.display, "swap");
      assert.ok(weights[face.family]?.includes(face.weight), `Unexpected family/weight: ${face.family} ${face.weight}`);
      const asset = sources.get(face.source);
      assert.ok(asset, `Unbound source: ${face.source}`);
      used.add(face.source);
      const local = { ...face, source: `/fonts/${asset}` };
      expected.set(key(local), local);
    }
  }
  assert.deepEqual([...used].sort(), [...sources.keys()].sort(), "Unused/missing font sources");
  for (const [family, allowed] of Object.entries(weights)) {
    assert.deepEqual([...new Set([...expected.values()].filter((f) => f.family === family).map((f) => f.weight))].sort(), allowed, `${family}: incomplete weights`);
  }
  assert.deepEqual(manifest.licenses.map((l) => l.family).sort(), Object.keys(weights).sort());
  for (const license of manifest.licenses) {
    assert.equal(license.spdx, "OFL-1.1");
    assert.match(license.upstream_revision, /^[0-9a-f]{40}$/);
    assert.ok(license.source_url.startsWith(`https://raw.githubusercontent.com/google/fonts/${license.upstream_revision}/ofl/`));
    await verifyReceiptFile(dir, license);
    assert.match(await fs.readFile(fontPath(dir, license.file), "utf8"), /SIL OPEN FONT LICENSE Version 1\.1/);
  }
  const receiptFiles = ["manifest.json", ...manifest.assets.map((a) => a.file), ...manifest.licenses.map((l) => l.file), ...manifest.responses.map((r) => r.file)];
  assert.deepEqual((await files(dir)).map((p) => path.relative(dir, p)).sort(), receiptFiles.sort(), "Font receipt/file closure mismatch");
  const faces = [...expected.values()];
  const css = await fs.readFile(path.join(root, "src/fonts.css"), "utf8");
  rejectRemoteFonts(css, "canonical font CSS");
  verifyFaceParity(parseFontFaces(css), faces, "canonical font CSS");
  const publicCss = await fs.readFile(path.join(root, "src/features/website-a/public-design.css"), "utf8");
  assert.ok(publicCss.startsWith('@import "../../fonts.css";'), "Shared chrome must mount the canonical faces");
  const appCss = await fs.readFile(path.join(root, "src/app.css"), "utf8");
  assert.ok(appCss.includes('@import "./fonts.css";'), "App entry must eagerly mount the canonical faces");
  const html = await fs.readFile(path.join(root, "index.html"), "utf8");
  rejectRemoteFonts(html, "source index");
  assert.ok(!/<link[^>]+rel=["']stylesheet["']/i.test(html), "Keep dispatcher app-CSS readiness metadata required");
  return { manifest, faces };
}

export async function verifyFontBuild(root, dist) {
  const { manifest, faces } = await verifyFontSources(root);
  const copied = path.join(dist, "fonts");
  assert.equal(await fs.readFile(path.join(copied, "manifest.json"), "utf8"), await fs.readFile(path.join(root, "public/fonts/manifest.json"), "utf8"), "Built font receipt drift");
  for (const item of [...manifest.assets, ...manifest.licenses, ...manifest.responses]) await verifyReceiptFile(copied, item, manifest.assets.includes(item));
  let faceFiles = 0;
  for (const file of await files(dist)) {
    if (!/\.(css|html)$/.test(file)) continue;
    const text = await fs.readFile(file, "utf8");
    rejectRemoteFonts(text, path.relative(dist, file));
    const owned = parseFontFaces(text).filter((f) => f.family in weights);
    if (owned.length) { verifyFaceParity(owned, faces, path.relative(dist, file)); faceFiles++; }
    if (["privacy.html", "terms.html", "data-deletion.html"].includes(path.relative(dist, file)))
      verifyFaceParity(owned, faces, `legal ${path.basename(file)}`);
  }
  assert.ok(faceFiles >= 4, "Expected compiled shared CSS and all three standalone legal font closures");
  // Follow eager imports only: a font in a later route chunk cannot satisfy
  // the login/assistant/billing entry's first-paint contract.
  const chunks = JSON.parse(await fs.readFile(path.join(dist, ".vite/manifest.json"), "utf8"));
  for (const entry of ["src/app-entry.tsx", "src/features/public-site/bootstrap.tsx"]) {
    const seen = new Set(), styles = new Set();
    const visit = (id) => {
      if (seen.has(id)) return;
      seen.add(id);
      const chunk = chunks[id];
      assert.ok(chunk, `Missing font entry dependency: ${id}`);
      for (const css of chunk.css ?? []) styles.add(css);
      for (const imported of chunk.imports ?? []) visit(imported);
    };
    visit(entry);
    const css = (await Promise.all([...styles].map((file) => fs.readFile(path.join(dist, file), "utf8")))).join("\n");
    // Independent app/public stylesheets may each carry the canonical faces;
    // per-file checks above enforce exact multiplicity within each stylesheet.
    const available = new Map(parseFontFaces(css).filter((f) => f.family in weights).map((f) => [key(f), f]));
    verifyFaceParity([...available.values()], faces, `${entry} eager CSS`);
  }
  const dispatcher = await fs.readFile(path.join(dist, chunks["index.html"].file), "utf8");
  const depFiles = /m\.f=(\[[^\]]*\])/.exec(dispatcher);
  const appDeps = /import\((["'`])\.\/app-entry-[^"'`]+\1\),__vite__mapDeps\((\[[\d,]*\])\)/.exec(dispatcher);
  assert.ok(depFiles && appDeps, "Dispatcher must preload the app entry CSS dependencies");
  const mapping = JSON.parse(depFiles[1]);
  const appStyles = JSON.parse(appDeps[2]).map((index) => mapping[index]).filter((file) => file.endsWith(".css"));
  const appCss = (await Promise.all(appStyles.map((file) => fs.readFile(path.join(dist, file), "utf8")))).join("\n");
  verifyFaceParity(parseFontFaces(appCss).filter((f) => f.family in weights), faces, "app-entry __vite__mapDeps CSS");
  const html = await fs.readFile(path.join(dist, "index.html"), "utf8");
  assert.ok(!/<link[^>]+rel=["']stylesheet["']/i.test(html), "Font-only entry link must not bypass app-CSS readiness metadata");
  const metadata = JSON.parse(await fs.readFile(path.join(dist, "build-version.json"), "utf8"));
  assert.ok(metadata.assets.some((p) => p.endsWith(".css")), "App CSS metadata is required");
  return { families: Object.keys(weights).length, faces: faces.length, files: manifest.assets.length, bytes: manifest.assets.reduce((n, a) => n + a.bytes, 0), faceFiles, appStyles };
}
