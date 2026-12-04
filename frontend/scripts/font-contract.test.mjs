import { test } from "node:test";
import assert from "node:assert/strict";
import { parseFontFaces, unicodeCoverage, verifyFaceParity, rejectRemoteFonts, verifyFontSources } from "./font-contract.mjs";
import path from "node:path";
import fs from "node:fs/promises";
import os from "node:os";

const sample = (range, source = "/fonts/sc.woff2") => `@font-face {font-family:"Noto Sans SC";font-style:normal;font-weight:400;font-display:swap;src:url("${source}") format("woff2");unicode-range:${range};}`;
test("Unicode-range minification preserves the exact covered set", () => {
  assert.deepEqual(unicodeCoverage("U+0000-00FF, U+0100-017F"), unicodeCoverage("u+0-17f"));
  assert.deepEqual(unicodeCoverage("U+4??"), unicodeCoverage("U+0400-04FF"));
  assert.throws(() => unicodeCoverage("U+500-400"));
});
test("complete segmented CJK face multiset passes; one missing subset fails", () => {
  const expected = parseFontFaces(sample("U+4E00-4E7F") + sample("U+4E80-4EFF", "/fonts/sc2.woff2"));
  verifyFaceParity(expected, expected, "complete CJK");
  assert.throws(() => verifyFaceParity(expected.slice(0, 1), expected, "missing CJK"), /multiset mismatch/);
});
test("duplicate faces, changed glyph bounds, weights and source paths fail", () => {
  const expected = parseFontFaces(sample("U+4E00-4EFF"));
  for (const changed of [
    [...expected, ...expected],
    parseFontFaces(sample("U+4E00-4EFE")),
    parseFontFaces(sample("U+4E00-4EFF").replace("font-weight:400", "font-weight:500")),
    parseFontFaces(sample("U+4E00-4EFF", "/fonts/foreign.woff2")),
  ]) assert.throws(() => verifyFaceParity(changed, expected, "changed"), /multiset mismatch/);
});
test("remote import or stylesheet references fail without a font waiver", () => {
  for (const text of [
    '@import url("https://fonts.googleapis.com/css2?family=Host+Grotesk");',
    '<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=Mona+Sans">',
    'src: url("https://fonts.gstatic.com/s/font.woff2")',
    '@import "https://foreign.example/font.css";',
  ]) assert.throws(() => rejectRemoteFonts(text, "remote"));
  rejectRemoteFonts(sample("U+4E00-4EFF"), "local");
});
test("the real acquired four-family receipt has complete digest and face closure", async () => {
  const { manifest, faces } = await verifyFontSources(path.resolve(import.meta.dirname, ".."));
  assert.equal(new Set(faces.map((f) => f.family)).size, 4);
  assert.ok(manifest.summary["Noto Sans SC"].files > 1, "CJK must retain segmented full coverage");
});
test("real CJK asset tampering and removal are rejected by the receipt", async (t) => {
  const original = path.resolve(import.meta.dirname, "..");
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "nyxid-font-receipt-"));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  await fs.cp(path.join(original, "public/fonts"), path.join(root, "public/fonts"), { recursive: true });
  const manifest = JSON.parse(await fs.readFile(path.join(root, "public/fonts/manifest.json"), "utf8"));
  const asset = manifest.assets.find((a) => a.file.startsWith("noto-sans-sc-"));
  const file = path.join(root, "public/fonts", asset.file);
  const bytes = await fs.readFile(file);
  const damaged = Buffer.from(bytes);
  damaged[damaged.length - 1] ^= 1;
  await fs.writeFile(file, damaged);
  await assert.rejects(verifyFontSources(root), /digest mismatch/);
  await fs.unlink(file);
  await assert.rejects(verifyFontSources(root), /ENOENT/);
});
