#!/usr/bin/env node
// Self-test for the PNG decoder and probe-row finder used by measure.mjs.
// Generates synthetic screenshots (with scaling, letterboxing, blur, noise and
// rotation), encodes them as PNG, then checks that the exact timestamp is
// recovered. Run with:  node selftest.mjs

import { deflateSync } from 'node:zlib';
import { decodePng, findProbe, parseCapture } from './measure.mjs';

// ---------------------------------------------------------------------------
// Minimal PNG encoder (RGBA, 8-bit, non-interlaced, all filter types)
// ---------------------------------------------------------------------------

const CRC_TABLE = (() => {
  const t = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c >>> 0;
  }
  return t;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) c = CRC_TABLE[(c ^ buf[i]) & 255] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const out = Buffer.alloc(12 + data.length);
  out.writeUInt32BE(data.length, 0);
  out.write(type, 4, 'latin1');
  data.copy(out, 8);
  out.writeUInt32BE(crc32(Buffer.concat([Buffer.from(type, 'latin1'), data])), 8 + data.length);
  return out;
}

function paeth(a, b, c) {
  const p = a + b - c;
  const pa = Math.abs(p - a);
  const pb = Math.abs(p - b);
  const pc = Math.abs(p - c);
  if (pa <= pb && pa <= pc) return a;
  if (pb <= pc) return b;
  return c;
}

function encodePng(w, h, rgba, { filterMode = 'cycle' } = {}) {
  const stride = w * 4;
  const raw = Buffer.alloc((stride + 1) * h);
  for (let y = 0; y < h; y++) {
    const rowOff = y * (stride + 1);
    const ft = filterMode === 'cycle' ? y % 5 : filterMode;
    raw[rowOff] = ft;
    const src = y * stride;
    for (let x = 0; x < stride; x++) {
      const v = rgba[src + x];
      const a = x >= 4 ? rgba[src + x - 4] : 0;
      const b = y > 0 ? rgba[(y - 1) * stride + x] : 0;
      const c = y > 0 && x >= 4 ? rgba[(y - 1) * stride + x - 4] : 0;
      let out;
      if (ft === 0) out = v;
      else if (ft === 1) out = (v - a) & 255;
      else if (ft === 2) out = (v - b) & 255;
      else if (ft === 3) out = (v - ((a + b) >> 1)) & 255;
      else out = (v - paeth(a, b, c)) & 255;
      raw[rowOff + 1 + x] = out;
    }
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8;   // bit depth
  ihdr[9] = 6;   // RGBA
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;
  const sig = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);
  return Buffer.concat([sig, chunk('IHDR', ihdr), chunk('IDAT', deflateSync(raw, { level: 6 })), chunk('IEND', Buffer.alloc(0))]);
}

// ---------------------------------------------------------------------------
// Synthetic probe images
// ---------------------------------------------------------------------------

const ZERO = Buffer.alloc(0);

function makeImage(w, h) {
  const data = Buffer.alloc(w * h * 4);
  for (let i = 3; i < data.length; i += 4) data[i] = 255; // opaque black
  return { w, h, data };
}

function fillRect(img, x0, y0, x1, y1, value) {
  const xStart = Math.max(0, x0);
  const xEnd = Math.min(img.w, x1);
  const yStart = Math.max(0, y0);
  const yEnd = Math.min(img.h, y1);
  for (let y = yStart; y < yEnd; y++) {
    let p = (y * img.w + xStart) * 4;
    for (let x = xStart; x < xEnd; x++, p += 4) {
      img.data[p] = value;
      img.data[p + 1] = value;
      img.data[p + 2] = value;
    }
  }
}

function probeCells(t) {
  const cells = [1, 1, 0];
  let ones = 0;
  for (let i = 31; i >= 0; i--) {
    const bit = (t >>> i) & 1;
    cells.push(bit);
    ones += bit;
  }
  cells.push(ones & 1);
  cells.push(0, 1, 1);
  return cells;
}

// Draw the row. Cell boundaries are rounded, so fractional block sizes scale
// the way a video scaler would.
function drawProbe(img, t, { x0 = 40, y0 = 40, block = 40, textMarks = true } = {}) {
  const cells = probeCells(t >>> 0);
  for (let i = 0; i < cells.length; i++) {
    if (!cells[i]) continue;
    const xa = Math.round(x0 + i * block);
    const xb = Math.round(x0 + (i + 1) * block);
    fillRect(img, xa, Math.round(y0), xb, Math.round(y0 + block), 255);
  }
  if (textMarks) {
    // Thin bright glyph-like strokes below the row: must not confuse detection.
    const fy = Math.round(y0 + block + 10);
    for (let i = 0; i < 12; i++) {
      const xa = Math.round(x0 + i * 14);
      fillRect(img, xa, fy, xa + 4, fy + 14, 255);
    }
  }
}

function boxBlur(img, x0, y0, x1, y1, radius = 1) {
  const { w, data } = img;
  const src = Buffer.from(data);
  for (let y = y0; y < y1 && y < img.h; y++) {
    for (let x = x0; x < x1 && x < w; x++) {
      let sum = 0;
      let n = 0;
      for (let dy = -radius; dy <= radius; dy++) {
        const yy = y + dy;
        if (yy < 0 || yy >= img.h) continue;
        for (let dx = -radius; dx <= radius; dx++) {
          const xx = x + dx;
          if (xx < 0 || xx >= w) continue;
          sum += src[(yy * w + xx) * 4];
          n++;
        }
      }
      const p = (y * w + x) * 4;
      const v = Math.round(sum / n);
      data[p] = data[p + 1] = data[p + 2] = v;
    }
  }
}

function addNoise(img, x0, y0, x1, y1, amplitude = 10) {
  const { w, data } = img;
  let seed = 123456789;
  const rnd = () => {
    seed = (seed * 1103515245 + 12345) >>> 0;
    return seed / 0x100000000;
  };
  for (let y = y0; y < y1 && y < img.h; y++) {
    for (let x = x0; x < x1 && x < w; x++) {
      const d = Math.round((rnd() * 2 - 1) * amplitude);
      const p = (y * w + x) * 4;
      for (let c = 0; c < 3; c++) data[p + c] = Math.max(0, Math.min(255, data[p + c] + d));
    }
  }
}

function rotate90rgba(img) {
  const { w, h, data } = img;
  const out = Buffer.alloc(w * h * 4);
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const s = (y * w + x) * 4;
      const d = (x * h + (h - 1 - y)) * 4;
      out[d] = data[s];
      out[d + 1] = data[s + 1];
      out[d + 2] = data[s + 2];
      out[d + 3] = data[s + 3];
    }
  }
  return { w: h, h: w, data: out };
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

let failures = 0;
let checks = 0;

function check(name, cond, detail = '') {
  checks++;
  if (cond) {
    console.log('  PASS  ' + name);
  } else {
    failures++;
    console.log('  FAIL  ' + name + (detail ? '  -- ' + detail : ''));
  }
}

function expectValue(name, img, t) {
  const png = encodePng(img.w, img.h, img.data);
  const gray = decodePng(png, { maxRows: 700 });
  const probe = findProbe(gray, { maxRows: 600 });
  check(name, probe != null, 'probe not found');
  if (!probe) return;
  check(name + ' value', probe.value === (t >>> 0), 'got 0x' + probe.value.toString(16) + ' want 0x' + (t >>> 0).toString(16));
}

console.log('PNG decoder / probe finder self-test');

// 1. Plain 1:1 with several bit patterns, cycling PNG filter types.
for (const t of [0x00000000, 0xffffffff, 0xdeadbeef, 0x80000000, 0x0000ffff]) {
  const img = makeImage(1920, 1200);
  drawProbe(img, t, { x0: 40, y0: 40, block: 40 });
  expectValue('plain 0x' + (t >>> 0).toString(16).padStart(8, '0'), img, t);
}

// 2. Letterboxed + scaled (blocks 32 px, content offset).
{
  const t = 0x1a2b3c4d;
  const img = makeImage(1920, 1200);
  drawProbe(img, t, { x0: 200, y0: 180, block: 32 });
  expectValue('letterboxed scale 0.8', img, t);
}

// 3. Fractional scale + blur + noise (lossy-video stress).
{
  const t = 0x7fffffff;
  const img = makeImage(1920, 1200);
  drawProbe(img, t, { x0: 137, y0: 61, block: 26.7 });
  boxBlur(img, 0, 0, 1500, 400, 1);
  addNoise(img, 0, 0, 1500, 400, 12);
  expectValue('fractional scale + blur + noise', img, t);
}

// 4. Rotated screenshot (tablet pose differs from page orientation).
{
  const t = 0xcafef00d;
  const img = makeImage(1600, 1000);
  drawProbe(img, t, { x0: 40, y0: 40, block: 40 });
  const rotated = rotate90rgba(img);
  const png = encodePng(rotated.w, rotated.h, rotated.data);
  const gray = decodePng(png);
  const probe = findProbe(gray, { maxRows: 600 });
  check('rotated 90 detected', probe != null);
  if (probe) {
    check('rotated 90 value', probe.value === t, 'got 0x' + probe.value.toString(16));
    check('rotated 90 reported rotation', probe.rotation !== 0, 'rotation=' + probe.rotation);
  }
}

// 5. Parity corruption must be rejected (flip one data cell).
{
  const t = 0x12345678;
  const img = makeImage(1920, 1200);
  drawProbe(img, t, { x0: 40, y0: 40, block: 40 });
  // cell index 3 is the first data cell; invert it.
  const cells = probeCells(t);
  const xa = Math.round(40 + 3 * 40);
  const xb = Math.round(40 + 4 * 40);
  fillRect(img, xa, 40, xb, 80, cells[3] ? 0 : 255);
  const gray = decodePng(encodePng(img.w, img.h, img.data), { maxRows: 700 });
  const probe = findProbe(gray, { maxRows: 600 });
  check('parity-corrupted image rejected', probe == null, probe ? 'decoded 0x' + probe.value.toString(16) : '');
}

// 6. Blank image must not decode.
{
  const img = makeImage(1920, 1200);
  const gray = decodePng(encodePng(img.w, img.h, img.data), { maxRows: 700 });
  check('blank image rejected', findProbe(gray, { maxRows: 600 }) == null);
}

// 7. decodePng ignores trailing bytes (screencap tail timestamp).
{
  const img = makeImage(640, 480);
  const png = encodePng(img.w, img.h, img.data);
  const gray = decodePng(Buffer.concat([png, Buffer.from('1796476622919792637\n')]), { maxRows: 700 });
  check('trailing bytes tolerated', gray.w === 640 && gray.h === 480);
}

// 8. parseCapture: leading timestamp, PNG, trailing timestamp.
{
  const img = makeImage(640, 480);
  drawProbe(img, 0xabcdef01, { x0: 20, y0: 20, block: 10 });
  const png = encodePng(img.w, img.h, img.data);
  const cap = Buffer.concat([Buffer.from('1796476622919792637\n'), png, Buffer.from('\n1796476623123456789\n')]);
  const parsed = parseCapture(cap);
  check('parseCapture lead', Math.abs(parsed.leadMs - 1796476622919.7925) < 0.01, String(parsed.leadMs));
  check('parseCapture tail', Math.abs(parsed.tailMs - 1796476623123.4568) < 0.01, String(parsed.tailMs));
  check('parseCapture png', parsed.png.readUInt32BE(0) === 0x89504e47);
}

// 9. All PNG filter types decode identically.
{
  const img = makeImage(300, 100);
  fillRect(img, 10, 10, 250, 80, 255);
  const ref = decodePng(encodePng(img.w, img.h, img.data, { filterMode: 0 }));
  for (const f of [1, 2, 3, 4]) {
    const g = decodePng(encodePng(img.w, img.h, img.data, { filterMode: f }));
    let same = true;
    for (let i = 0; i < Math.min(ref.data.length, g.data.length); i++) {
      if (Math.abs(ref.data[i] - g.data[i]) > 0) { same = false; break; }
    }
    check('filter type ' + f, same);
  }
}

console.log('');
console.log(failures === 0 ? 'ALL ' + checks + ' CHECKS PASSED' : failures + ' of ' + checks + ' CHECKS FAILED');
process.exit(failures === 0 ? 0 : 1);
