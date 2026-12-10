// Verifies CJK (SC/TC/HK/JA/KO) and color emoji font coverage and real
// Chromium headless rendering inside the machine container image.
import assert from 'node:assert/strict';
import {spawn, spawnSync} from 'node:child_process';
import {once} from 'node:events';
import fs from 'node:fs/promises';
import http from 'node:http';
import path from 'node:path';
import {pathToFileURL} from 'node:url';
import {inflateSync} from 'node:zlib';

const PNG_SIGNATURE = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);

export const ISSUE_3384_HTML =
  '<!doctype html><meta charset="utf-8"><main style="font:48px sans-serif">Ticket 42 工单复核 OK</main>';
export const ISSUE_3384_TOFU_HTML =
  '<!doctype html><meta charset="utf-8"><main style="font:48px sans-serif">Ticket 42 &#xE000;&#xE000;&#xE000;&#xE000; OK</main>';
export const CJK_EMOJI_HTML =
  '<!doctype html><meta charset="utf-8"><main style="font:40px sans-serif">繁體複核 日本語カナ 한국어 ✅🎉</main>';
export const CJK_EMOJI_TOFU_HTML =
  '<!doctype html><meta charset="utf-8"><main style="font:40px sans-serif">&#xE000;&#xE000;&#xE000;&#xE000; &#xE000;&#xE000;&#xE000;&#xE000;&#xE000; &#xE000;&#xE000;&#xE000; &#xE000;&#xE000;</main>';

const REQUIRED_LANGS = ['zh', 'zh-cn', 'zh-tw', 'zh-hk', 'ja', 'ko'];
const REQUIRED_CHARSETS = [
  ['zh_issue_3384', '5de5,5355,590d,6838'],
  ['zh_traditional', '7e41,9ad4,8907,6838'],
  ['ja', '65e5,672c,8a9e,3042,30ab,30ca'],
  ['ko', 'd55c,ad6d,c5b4'],
  ['emoji', '2705,1f389,1f600'],
];

function paeth(a, b, c) {
  const p = a + b - c;
  const pa = Math.abs(p - a);
  const pb = Math.abs(p - b);
  const pc = Math.abs(p - c);
  if (pa <= pb && pa <= pc) return a;
  if (pb <= pc) return b;
  return c;
}

export function decodePng(buffer) {
  assert(Buffer.isBuffer(buffer) && buffer.length >= 33, 'PNG buffer too small');
  assert(buffer.subarray(0, 8).equals(PNG_SIGNATURE), 'invalid PNG signature');
  let pos = 8;
  let width = 0;
  let height = 0;
  let bitDepth = 0;
  let colorType = -1;
  const idatChunks = [];
  while (pos + 12 <= buffer.length) {
    const length = buffer.readUInt32BE(pos);
    const type = buffer.subarray(pos + 4, pos + 8).toString('ascii');
    const dataStart = pos + 8;
    const dataEnd = dataStart + length;
    assert(dataEnd + 4 <= buffer.length, `truncated PNG chunk ${type}`);
    if (type === 'IHDR') {
      width = buffer.readUInt32BE(dataStart);
      height = buffer.readUInt32BE(dataStart + 4);
      bitDepth = buffer[dataStart + 8];
      colorType = buffer[dataStart + 9];
      const compression = buffer[dataStart + 10];
      const filter = buffer[dataStart + 11];
      const interlace = buffer[dataStart + 12];
      assert.equal(bitDepth, 8, `unsupported PNG bit depth ${bitDepth}`);
      assert.equal(compression, 0, `unsupported PNG compression ${compression}`);
      assert.equal(filter, 0, `unsupported PNG filter method ${filter}`);
      assert.equal(interlace, 0, `unsupported interlaced PNG ${interlace}`);
    } else if (type === 'IDAT') {
      idatChunks.push(buffer.subarray(dataStart, dataEnd));
    } else if (type === 'IEND') {
      break;
    }
    pos = dataEnd + 4;
  }
  const channelsByType = {0: 1, 2: 3, 4: 2, 6: 4};
  const bpp = channelsByType[colorType];
  assert(width > 0 && height > 0 && bpp, `unsupported PNG header: ${width}x${height} colorType=${colorType}`);
  const inflated = inflateSync(Buffer.concat(idatChunks));
  const stride = width * bpp;
  assert.equal(inflated.length, height * (stride + 1), 'unexpected PNG scanline byte count');
  const raw = new Uint8Array(height * stride);
  for (let y = 0; y < height; y++) {
    const rowStart = y * (stride + 1);
    const filterType = inflated[rowStart];
    const outStart = y * stride;
    for (let i = 0; i < stride; i++) {
      const x = inflated[rowStart + 1 + i];
      const a = i >= bpp ? raw[outStart + i - bpp] : 0;
      const b = y > 0 ? raw[outStart - stride + i] : 0;
      const c = y > 0 && i >= bpp ? raw[outStart - stride + i - bpp] : 0;
      let recon;
      if (filterType === 0) recon = x;
      else if (filterType === 1) recon = (x + a) & 255;
      else if (filterType === 2) recon = (x + b) & 255;
      else if (filterType === 3) recon = (x + ((a + b) >> 1)) & 255;
      else if (filterType === 4) recon = (x + paeth(a, b, c)) & 255;
      else throw new Error(`unsupported PNG filter type ${filterType}`);
      raw[outStart + i] = recon;
    }
  }
  const rgb = new Uint8Array(width * height * 3);
  for (let p = 0; p < width * height; p++) {
    const src = p * bpp;
    const dst = p * 3;
    if (colorType === 0 || colorType === 4) {
      rgb[dst] = raw[src];
      rgb[dst + 1] = raw[src];
      rgb[dst + 2] = raw[src];
    } else {
      rgb[dst] = raw[src];
      rgb[dst + 1] = raw[src + 1];
      rgb[dst + 2] = raw[src + 2];
    }
  }
  return {width, height, rgb};
}

export function countDifferentPixels(a, b, threshold = 30) {
  assert.equal(a.width, b.width, 'PNG width mismatch');
  assert.equal(a.height, b.height, 'PNG height mismatch');
  let diff = 0;
  for (let i = 0; i < a.rgb.length; i += 3) {
    const delta =
      Math.abs(a.rgb[i] - b.rgb[i]) +
      Math.abs(a.rgb[i + 1] - b.rgb[i + 1]) +
      Math.abs(a.rgb[i + 2] - b.rgb[i + 2]);
    if (delta > threshold) diff++;
  }
  return diff;
}

export function countChromaticPixels(image, threshold = 40) {
  let chromatic = 0;
  for (let i = 0; i < image.rgb.length; i += 3) {
    const r = image.rgb[i];
    const g = image.rgb[i + 1];
    const b = image.rgb[i + 2];
    if (Math.max(r, g, b) - Math.min(r, g, b) > threshold) chromatic++;
  }
  return chromatic;
}

function defaultRun(command, args) {
  const result = spawnSync(command, args, {encoding: 'utf8'});
  assert.equal(result.status, 0, `${command} ${args.join(' ')} failed (status ${result.status}): ${result.stderr}`);
  return result.stdout;
}

export function verifyFontconfig({run = defaultRun} = {}) {
  const langs = {};
  let zhLines = [];
  for (const lang of REQUIRED_LANGS) {
    const lines = run('fc-list', [`:lang=${lang}`])
      .split('\n')
      .map(line => line.trim())
      .filter(Boolean);
    assert(lines.length > 0, `fc-list :lang=${lang} must be non-empty`);
    langs[lang] = lines.length;
    if (lang === 'zh') zhLines = lines;
  }

  const charsets = {};
  for (const [label, charset] of REQUIRED_CHARSETS) {
    const lines = run('fc-list', [`:charset=${charset}`])
      .split('\n')
      .map(line => line.trim())
      .filter(Boolean);
    assert(lines.length > 0, `fc-list :charset=${charset} (${label}) must be non-empty`);
    charsets[label] = lines.length;
  }

  const cjkMatch = run('fc-match', ['-f', '%{family}|%{file}\n', ':charset=5de5,5355,590d,6838']).trim();
  assert(cjkMatch.length > 0, 'fc-match must resolve issue #3384 CJK glyphs');

  const emojiMatch = run('fc-match', ['-f', '%{family}|%{color}\n', ':charset=1f600']).trim();
  assert(emojiMatch.endsWith('|True'), `expected a color emoji font for U+1F600, got: ${emojiMatch}`);

  return {langs, charsets, cjkMatch, emojiMatch, zhCount: zhLines.length};
}

function runAsync(command, args, timeoutMs = 30000) {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, {stdio: ['ignore', 'ignore', 'pipe']});
    let stderr = '';
    child.stderr.on('data', chunk => {
      stderr += chunk.toString('utf8');
    });
    const timer = setTimeout(() => {
      child.kill('SIGKILL');
      reject(new Error(`${command} timed out after ${timeoutMs} ms: ${stderr.slice(-1000)}`));
    }, timeoutMs);
    child.on('error', err => {
      clearTimeout(timer);
      reject(err);
    });
    child.on('close', (status, signal) => {
      clearTimeout(timer);
      resolve({status, signal, stderr});
    });
  });
}

export async function verifyChromiumCjkRendering({
  chromium = 'chromium',
  browserUser = 'devbrowser',
  screenshotDir = process.env.NYXID_TEST_SCREENSHOT_DIR,
} = {}) {
  const pages = {
    '/issue': ISSUE_3384_HTML,
    '/issue-tofu': ISSUE_3384_TOFU_HTML,
    '/cjk-emoji': CJK_EMOJI_HTML,
    '/cjk-emoji-tofu': CJK_EMOJI_TOFU_HTML,
    '/glyph-gong': '<!doctype html><meta charset="utf-8"><main style="font:48px sans-serif">工</main>',
    '/glyph-he': '<!doctype html><meta charset="utf-8"><main style="font:48px sans-serif">核</main>',
  };

  const server = http.createServer((req, res) => {
    const html = pages[req.url];
    if (!html) {
      res.writeHead(404);
      res.end('not found');
      return;
    }
    res.writeHead(200, {'content-type': 'text/html; charset=utf-8'});
    res.end(html);
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');

  const tempDir = await fs.mkdtemp('/tmp/nyxid-font-check-');
  const asRoot = typeof process.getuid === 'function' && process.getuid() === 0;
  let uid;
  let gid;
  if (asRoot) {
    uid = Number(defaultRun('id', ['-u', browserUser]).trim());
    gid = Number(defaultRun('id', ['-g', browserUser]).trim());
    await fs.chown(tempDir, uid, gid);
  }
  await fs.chmod(tempDir, 0o755);

  const render = async (name, route) => {
    const profileDir = path.join(tempDir, `profile-${name}`);
    const screenshotPath = path.join(tempDir, `${name}.png`);
    await fs.mkdir(profileDir, {mode: 0o700});
    if (asRoot) await fs.chown(profileDir, uid, gid);
    const url = `http://127.0.0.1:${server.address().port}${route}`;
    const chromiumArgs = [
      '--headless=new',
      '--no-first-run',
      '--disable-gpu',
      `--user-data-dir=${profileDir}`,
      '--window-size=900,140',
      `--screenshot=${screenshotPath}`,
      url,
    ];
    const result = asRoot
      ? await runAsync('runuser', ['-u', browserUser, '--', chromium, ...chromiumArgs])
      : await runAsync(chromium, chromiumArgs);
    assert.equal(result.status, 0, `headless Chromium render failed for ${route}: ${result.stderr}`);
    const bytes = await fs.readFile(screenshotPath);
    return {bytes, image: decodePng(bytes)};
  };

  try {
    const issue = await render('issue', '/issue');
    const issueTofu = await render('issue-tofu', '/issue-tofu');
    const issueDiffPixels = countDifferentPixels(issue.image, issueTofu.image);
    assert(
      issueDiffPixels >= 500,
      `issue #3384 HTML rendered identically to tofu boxes (diff_pixels=${issueDiffPixels})`,
    );

    const cjkEmoji = await render('cjk-emoji', '/cjk-emoji');
    const cjkEmojiTofu = await render('cjk-emoji-tofu', '/cjk-emoji-tofu');
    const cjkEmojiDiffPixels = countDifferentPixels(cjkEmoji.image, cjkEmojiTofu.image);
    assert(
      cjkEmojiDiffPixels >= 500,
      `TC/JA/KO/emoji HTML rendered identically to tofu boxes (diff_pixels=${cjkEmojiDiffPixels})`,
    );
    const emojiChromaticPixels = countChromaticPixels(cjkEmoji.image);
    assert(
      emojiChromaticPixels >= 100,
      `expected color emoji pixels in Chromium render, got chromatic_pixels=${emojiChromaticPixels}`,
    );

    const glyphGong = await render('glyph-gong', '/glyph-gong');
    const glyphHe = await render('glyph-he', '/glyph-he');
    const distinctGlyphDiffPixels = countDifferentPixels(glyphGong.image, glyphHe.image);
    assert(
      distinctGlyphDiffPixels >= 100,
      `distinct Han characters 工 and 核 rendered identically (diff_pixels=${distinctGlyphDiffPixels})`,
    );

    if (screenshotDir) {
      await fs.mkdir(screenshotDir, {recursive: true});
      await fs.writeFile(path.join(screenshotDir, 'cjk-issue-3384.png'), issue.bytes);
      await fs.writeFile(path.join(screenshotDir, 'cjk-emoji-coverage.png'), cjkEmoji.bytes);
    }

    return {
      issueBytes: issue.bytes.length,
      issueTofuBytes: issueTofu.bytes.length,
      issueDiffPixels,
      cjkEmojiBytes: cjkEmoji.bytes.length,
      cjkEmojiTofuBytes: cjkEmojiTofu.bytes.length,
      cjkEmojiDiffPixels,
      emojiChromaticPixels,
      distinctGlyphDiffPixels,
    };
  } finally {
    server.close();
    await fs.rm(tempDir, {recursive: true, force: true});
  }
}

export async function verifyMachineFonts(options = {}) {
  const fontconfig = verifyFontconfig(options);
  const rendering = await verifyChromiumCjkRendering(options);
  console.log(
    'CJK & emoji fonts:',
    JSON.stringify({
      zh_faces: fontconfig.zhCount,
      cjk_match: fontconfig.cjkMatch,
      emoji_match: fontconfig.emojiMatch,
      issue_diff_pixels: rendering.issueDiffPixels,
      cjk_emoji_diff_pixels: rendering.cjkEmojiDiffPixels,
      emoji_chromatic_pixels: rendering.emojiChromaticPixels,
      distinct_glyph_diff_pixels: rendering.distinctGlyphDiffPixels,
    }),
  );
  return {fontconfig, rendering};
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  await verifyMachineFonts();
}
