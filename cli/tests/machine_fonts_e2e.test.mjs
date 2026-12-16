import assert from 'node:assert/strict';
import {test} from 'node:test';
import {deflateSync} from 'node:zlib';
import {
  countChromaticPixels,
  countDifferentPixels,
  decodePng,
  verifyFontconfig,
} from './machine_fonts_e2e.mjs';

function makePng(width, height, colorType, rows, filterTypes) {
  const channels = {0: 1, 2: 3, 4: 2, 6: 4}[colorType];
  const stride = width * channels;
  const raw = Buffer.alloc(height * (stride + 1));
  const paeth = (a, b, c) => {
    const p = a + b - c;
    const pa = Math.abs(p - a);
    const pb = Math.abs(p - b);
    const pc = Math.abs(p - c);
    return pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
  };
  for (let y = 0; y < height; y++) {
    const filter = filterTypes[y];
    const rowOffset = y * (stride + 1);
    raw[rowOffset] = filter;
    for (let i = 0; i < stride; i++) {
      const x = rows[y * stride + i];
      const a = i >= channels ? rows[y * stride + i - channels] : 0;
      const b = y > 0 ? rows[(y - 1) * stride + i] : 0;
      const c = y > 0 && i >= channels ? rows[(y - 1) * stride + i - channels] : 0;
      let encoded;
      if (filter === 0) encoded = x;
      else if (filter === 1) encoded = (x - a) & 255;
      else if (filter === 2) encoded = (x - b) & 255;
      else if (filter === 3) encoded = (x - ((a + b) >> 1)) & 255;
      else if (filter === 4) encoded = (x - paeth(a, b, c)) & 255;
      raw[rowOffset + 1 + i] = encoded;
    }
  }
  const chunk = (type, data) => {
    const out = Buffer.alloc(12 + data.length);
    out.writeUInt32BE(data.length, 0);
    out.write(type, 4, 4, 'ascii');
    data.copy(out, 8);
    // CRC is not validated by the decoder, write zeroed trailing 4 bytes.
    return out;
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8;
  ihdr[9] = colorType;
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk('IHDR', ihdr),
    chunk('IDAT', deflateSync(raw)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

test('decodePng handles all five scanline filters and measures pixel diffs and chromatic pixels', () => {
  const width = 3;
  const height = 5;
  const rgba = new Uint8Array(width * height * 4);
  for (let p = 0; p < width * height; p++) {
    rgba[p * 4] = 250;
    rgba[p * 4 + 1] = 250;
    rgba[p * 4 + 2] = 250;
    rgba[p * 4 + 3] = 255;
  }
  // One dark grayscale pixel and two bright green pixels across distinct filter rows.
  rgba.set([10, 10, 10, 255], (1 * width + 1) * 4);
  rgba.set([30, 210, 60, 255], (3 * width + 0) * 4);
  rgba.set([20, 200, 50, 255], (4 * width + 2) * 4);

  const a = decodePng(makePng(width, height, 6, rgba, [0, 1, 2, 3, 4]));
  assert.equal(a.width, width);
  assert.equal(a.height, height);
  assert.equal(countDifferentPixels(a, a), 0);
  assert.equal(countChromaticPixels(a), 2);

  const bBytes = new Uint8Array(rgba);
  bBytes.set([250, 250, 250, 255], (1 * width + 1) * 4);
  const b = decodePng(makePng(width, height, 6, bBytes, [4, 3, 2, 1, 0]));
  assert.equal(countDifferentPixels(a, b), 1);

  const gray = decodePng(makePng(2, 1, 0, new Uint8Array([0, 255]), [0]));
  assert.equal(countChromaticPixels(gray), 0);
  assert.deepEqual(Array.from(gray.rgb), [0, 0, 0, 255, 255, 255]);
});

test('verifyFontconfig accepts full CJK + color emoji coverage and rejects missing zh or monochrome emoji', () => {
  const healthyRun = (cmd, args) => {
    if (cmd === 'fc-list') return '/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc: Noto Sans CJK SC\n';
    if (cmd === 'fc-match' && args.at(-1) === ':charset=5de5,5355,590d,6838') {
      return 'Noto Sans CJK SC|/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc\n';
    }
    if (cmd === 'fc-match' && args.at(-1) === ':charset=1f600') {
      return 'Noto Color Emoji|True\n';
    }
    throw new Error(`unexpected ${cmd} ${args.join(' ')}`);
  };

  const result = verifyFontconfig({run: healthyRun});
  assert.equal(result.zhCount, 1);
  assert.equal(result.emojiMatch, 'Noto Color Emoji|True');

  assert.throws(
    () =>
      verifyFontconfig({
        run: (cmd, args) => (cmd === 'fc-list' && args[0] === ':lang=zh' ? '' : healthyRun(cmd, args)),
      }),
    /fc-list :lang=zh must be non-empty/,
  );

  assert.throws(
    () =>
      verifyFontconfig({
        run: (cmd, args) =>
          cmd === 'fc-match' && args.at(-1) === ':charset=1f600'
            ? 'Nimbus Sans|False\n'
            : healthyRun(cmd, args),
      }),
    /expected a color emoji font/,
  );
});
