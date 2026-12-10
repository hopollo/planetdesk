#!/usr/bin/env node
// Camera-free glass-to-glass latency measurement for PlanetDesk.
//
// How it works:
//   1. probe.html paints the PC wall clock (ms, mod 2^32) as a row of large
//      black/white blocks on the streamed monitor.
//   2. For every sample we ask the tablet for its clock and take a screenshot.
//      The tablet timestamp is read immediately before `screencap` in the same
//      remote shell command, so it brackets the moment the framebuffer is read.
//   3. We estimate the tablet->PC clock offset with a min-RTT round trip.
//   4. The screenshot is decoded, the block row is located (tolerating scaling,
//      letterboxing and rotation) and the displayed PC timestamp is read.
//   5. latency = capture_time_in_PC_clock - displayed_time.
//      This signed value is reported as a relative offset (negative = the
//      displayed frame is ahead of the capture stamp, i.e. faster). Its
//      magnitude is also reported as a positive absolute latency in ms.
//
// Only Node built-ins are used. PNG decoding is implemented here with zlib.
//
// Usage:
//   node measure.mjs --label planetdesk --n 30
//   node measure.mjs --label baseline --n 30 --serial T81164GB23502452816
//
// Output: <repo>/rea/latency-<label>.json (plus per-sample console lines).

import { spawn } from 'node:child_process';
import { inflateSync } from 'node:zlib';
import { writeFileSync, mkdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(HERE, '..', '..', '..');
const DEFAULT_SERIAL = 'T81164GB23502452816';

const MOD32 = 2 ** 32;
const CAPTURE_CMD = 'date +%s%N; screencap -p; date +%s%N';

// ---------------------------------------------------------------------------
// PNG decoding (8-bit gray / RGB / gray+alpha / RGBA, non-interlaced)
// ---------------------------------------------------------------------------

function paeth(a, b, c) {
  const p = a + b - c;
  const pa = Math.abs(p - a);
  const pb = Math.abs(p - b);
  const pc = Math.abs(p - c);
  if (pa <= pb && pa <= pc) return a;
  if (pb <= pc) return b;
  return c;
}

/**
 * Decode a PNG buffer into grayscale.
 * Returns { w, h, data } where data is one luminance byte per pixel.
 * Only the first `maxRows` rows are unfiltered (screencap images are tall and
 * we only ever inspect the top region).
 */
export function decodePng(buf, { maxRows = Infinity } = {}) {
  if (!Buffer.isBuffer(buf)) buf = Buffer.from(buf);
  if (buf.length < 8) throw new Error('PNG too short');
  const sig = [137, 80, 78, 71, 13, 10, 26, 10];
  for (let i = 0; i < 8; i++) if (buf[i] !== sig[i]) throw new Error('bad PNG signature');

  let pos = 8;
  let ihdr = null;
  const idat = [];
  while (pos + 8 <= buf.length) {
    const len = buf.readUInt32BE(pos);
    const type = buf.toString('latin1', pos + 4, pos + 8);
    const start = pos + 8;
    const end = start + len;
    if (end + 4 > buf.length) break;
    if (type === 'IHDR') {
      ihdr = {
        width: buf.readUInt32BE(start),
        height: buf.readUInt32BE(start + 4),
        bitDepth: buf[start + 8],
        colorType: buf[start + 9],
        interlace: buf[start + 12],
      };
    } else if (type === 'IDAT') {
      idat.push(buf.subarray(start, end));
    } else if (type === 'IEND') {
      break;
    }
    pos = end + 4;
  }
  if (!ihdr) throw new Error('PNG has no IHDR');
  if (ihdr.bitDepth !== 8) throw new Error('unsupported PNG bit depth ' + ihdr.bitDepth);
  if (ihdr.interlace !== 0) throw new Error('interlaced PNG not supported');

  const channels = { 0: 1, 2: 3, 4: 2, 6: 4 }[ihdr.colorType];
  if (!channels) throw new Error('unsupported PNG color type ' + ihdr.colorType);

  const { width, height } = ihdr;
  const stride = width * channels;
  const rows = Math.min(height, Math.max(0, maxRows | 0) || height);
  const raw = inflateSync(Buffer.concat(idat));
  if (raw.length < (stride + 1) * rows) {
    throw new Error('PNG image data truncated');
  }

  const bpp = channels;
  const out = new Uint8Array(stride * rows);
  for (let y = 0; y < rows; y++) {
    const rowStart = y * (stride + 1);
    const filter = raw[rowStart];
    const src = rowStart + 1;
    const dst = y * stride;
    const prev = (y - 1) * stride;
    for (let x = 0; x < stride; x++) {
      const a = x >= bpp ? out[dst + x - bpp] : 0;
      const b = y > 0 ? out[prev + x] : 0;
      const c = y > 0 && x >= bpp ? out[prev + x - bpp] : 0;
      let v = raw[src + x];
      switch (filter) {
        case 0: break;
        case 1: v += a; break;
        case 2: v += b; break;
        case 3: v += (a + b) >> 1; break;
        case 4: v += paeth(a, b, c); break;
        default: throw new Error('bad PNG filter ' + filter);
      }
      out[dst + x] = v & 255;
    }
  }

  const gray = new Uint8Array(width * rows);
  const n = width * rows;
  if (channels === 1) {
    gray.set(out.subarray(0, n));
  } else if (channels === 2) {
    for (let i = 0, p = 0; i < n; i++, p += 2) gray[i] = out[p];
  } else if (channels === 3) {
    for (let i = 0, p = 0; i < n; i++, p += 3) {
      gray[i] = (77 * out[p] + 150 * out[p + 1] + 29 * out[p + 2]) >> 8;
    }
  } else {
    for (let i = 0, p = 0; i < n; i++, p += 4) {
      gray[i] = (77 * out[p] + 150 * out[p + 1] + 29 * out[p + 2]) >> 8;
    }
  }
  // h is the number of decoded rows (rows <= height when maxRows was used),
  // so callers never index past the end of `data` (e.g. when rotating).
  return { w: width, h: rows, fullHeight: height, data: gray };
}

// ---------------------------------------------------------------------------
// Probe row detection / decoding
// ---------------------------------------------------------------------------

function patchMean(img, cx, cy, half) {
  const { w, h, data } = img;
  const x0 = Math.max(0, Math.round(cx - half));
  const x1 = Math.min(w - 1, Math.round(cx + half));
  const y0 = Math.max(0, Math.round(cy - half));
  const y1 = Math.min(h - 1, Math.round(cy + half));
  let sum = 0;
  let n = 0;
  for (let y = y0; y <= y1; y++) {
    const base = y * w;
    for (let x = x0; x <= x1; x++) {
      sum += data[base + x];
      n++;
    }
  }
  return n ? sum / n : 0;
}

function rotate180(img) {
  const { w, h, data } = img;
  const out = new Uint8Array(w * h);
  for (let y = 0; y < h; y++) {
    const src = y * w;
    const dst = (h - 1 - y) * w;
    for (let x = 0; x < w; x++) out[dst + (w - 1 - x)] = data[src + x];
  }
  return { w, h, data: out };
}

function rotate90(img) {
  // clockwise: dst[x][h-1-y] = src[y][x]
  const { w, h, data } = img;
  const out = new Uint8Array(w * h);
  for (let y = 0; y < h; y++) {
    const src = y * w;
    for (let x = 0; x < w; x++) {
      out[x * h + (h - 1 - y)] = data[src + x];
    }
  }
  return { w: h, h: w, data: out };
}

// Find rows whose leftmost bright run is consistent across consecutive lines.
// The probe row is the only element with a long, solid bright run starting at
// an almost constant x, so a band of such rows identifies it. Everything is
// measured, so scaling/letterboxing does not matter.
function findBands(img, { maxRows = 600 } = {}) {
  const { w, h, data } = img;
  const limit = Math.min(h, maxRows);
  let maxLum = 0;
  for (let i = 0, n = w * limit; i < n; i++) if (data[i] > maxLum) maxLum = data[i];
  const thr = Math.max(96, Math.round(maxLum * 0.55));
  if (maxLum < 64) return { thr, maxLum, bands: [] };

  const bands = [];
  let cur = null;
  for (let y = 0; y < limit; y++) {
    const base = y * w;
    let x0 = -1;
    for (let x = 0; x < w; x++) {
      if (data[base + x] >= thr) { x0 = x; break; }
    }
    if (x0 < 0) { if (cur) { bands.push(cur); cur = null; } continue; }
    let len = 0;
    while (x0 + len < w && data[base + x0 + len] >= thr) len++;
    if (len < 16 || len > w * 0.6) { if (cur) { bands.push(cur); cur = null; } continue; }

    if (cur && Math.abs(x0 - cur.x0) <= 3 && Math.abs(len - cur.len) <= Math.max(4, cur.len * 0.25)) {
      cur.y1 = y;
      cur.rows++;
      cur.x0 += (x0 - cur.x0) / cur.rows;
      cur.len += (len - cur.len) / cur.rows;
    } else {
      if (cur) bands.push(cur);
      cur = { y0: y, y1: y, rows: 1, x0, len };
    }
  }
  if (cur) bands.push(cur);
  return { thr, maxLum, bands };
}

function decodeBand(img, band, thr) {
  const { w, h, data } = img;
  const y = Math.round((band.y0 + band.y1) / 2);
  const base = y * w;
  const x0 = Math.round(band.x0);
  if (x0 < 0 || x0 >= w) return null;

  let run = 0;
  while (x0 + run < w && data[base + x0 + run] >= thr) run++;
  let endX = -1;
  for (let x = w - 1; x >= x0; x--) {
    if (data[base + x] >= thr) { endX = x; break; }
  }
  if (endX < 0) return null;

  const span = endX + 1 - x0;
  const guesses = [];
  if (span >= 39) guesses.push(span / 39);
  if (run >= 4) guesses.push(run / 2);
  if (guesses.length === 2 && Math.abs(guesses[0] - guesses[1]) > 0.5) {
    guesses.push((guesses[0] + guesses[1]) / 2);
  }
  if (process.env.LATENCY_DEBUG) {
    console.error('[debug]     x0=' + x0 + ' y=' + y + ' run=' + run + ' endX=' + endX + ' span=' + span + ' guesses=' + guesses.map((g) => g.toFixed(2)).join(','));
  }

  let best = null;
  for (const b of guesses) {
    const r = decodeWithBlock(img, x0, y, b, band, thr);
    if (r && r.valid) return r;
    if (r && (!best || r.score > best.score)) best = r;
  }
  return best;
}

function decodeWithBlock(img, x0, y, b, band, thr) {
  const { w, h, data } = img;
  if (!(b >= 4 && b <= w / 2)) return null;

  const bandHalf = Math.max(1, Math.floor((band.y1 - band.y0 + 1) / 2));
  const half = Math.max(1, Math.min(bandHalf, Math.floor(b * 0.25), 10));

  const cellAt = (i) => patchMean(img, x0 + (i + 0.5) * b, y, half);

  const whites = [0, 1, 37, 38].map(cellAt);
  const guards = [2, 36].map(cellAt);
  const whiteLum = whites.reduce((a, v) => a + v, 0) / whites.length;
  const blackLum = guards.reduce((a, v) => a + v, 0) / guards.length;
  const contrast = whiteLum - blackLum;
  if (contrast < 40) {
    return { valid: false, reason: 'low contrast (' + whiteLum.toFixed(0) + '/' + blackLum.toFixed(0) + ')' };
  }
  const cellThr = (whiteLum + blackLum) / 2;

  let value = 0;
  let ones = 0;
  let calibrationOk = true;
  for (let i = 0; i < 32; i++) {
    const lum = cellAt(3 + i);
    const bit = lum > cellThr ? 1 : 0;
    value = ((value * 2) + bit) >>> 0;
    ones += bit;
  }
  const parityBit = cellAt(35) > cellThr ? 1 : 0;
  const parityOk = parityBit === (ones & 1);

  // Cross-check calibration cells using the measured threshold.
  for (const i of [0, 1, 37, 38]) if (!(cellAt(i) > cellThr)) calibrationOk = false;
  for (const i of [2, 36]) if (cellAt(i) > cellThr) calibrationOk = false;

  // Geometry sanity: the last white calibration cell should sit ~39 blocks
  // after the first cell.
  const spanEnd = x0 + 39 * b;
  let rightmost = -1;
  const rowBase = y * w;
  for (let x = Math.min(w - 1, Math.round(spanEnd + b)); x >= Math.max(0, Math.round(spanEnd - b)); x--) {
    if (data[rowBase + x] >= thr) { rightmost = x; break; }
  }
  const endOk = rightmost >= 0 && Math.abs(rightmost - (spanEnd - 1)) <= Math.max(2, b * 0.2);

  const valid = parityOk && calibrationOk && endOk;
  return {
    valid,
    value,
    parityOk,
    calibrationOk,
    endOk,
    b,
    x0,
    y,
    whiteLum,
    blackLum,
    score: (calibrationOk ? 1 : 0) + (endOk ? 1 : 0) + (parityOk ? 0.5 : 0),
    reason: valid ? 'ok' : (!parityOk ? 'parity' : !calibrationOk ? 'calibration' : 'geometry'),
  };
}

function findProbeOnce(img) {
  const { thr, bands } = findBands(img);
  const candidates = bands.filter((b) => b.rows >= 4);
  if (process.env.LATENCY_DEBUG) {
    console.error('[debug] bands=' + bands.length + ' candidates=' + candidates.length + ' thr=' + thr);
    for (const b of candidates.slice(0, 8)) {
      console.error('[debug]   band y=' + b.y0 + '..' + b.y1 + ' x0=' + b.x0.toFixed(1) + ' len=' + b.len.toFixed(1));
    }
  }
  candidates.sort((a, b) => {
    const ha = a.y1 - a.y0 + 1;
    const hb = b.y1 - b.y0 + 1;
    const sa = Math.abs(ha - a.len / 2) / Math.max(1, a.len / 2) + (a.rows < 6 ? 0.3 : 0);
    const sb = Math.abs(hb - b.len / 2) / Math.max(1, b.len / 2) + (b.rows < 6 ? 0.3 : 0);
    return sa - sb;
  });
  for (const band of candidates.slice(0, 8)) {
    const r = decodeBand(img, band, thr);
    if (process.env.LATENCY_DEBUG) {
      console.error('[debug]   decode y=' + band.y0 + '..' + band.y1 + ' -> ' + (r ? (r.valid ? 'valid 0x' + r.value.toString(16) : 'invalid ' + r.reason) : 'null'));
    }
    if (r && r.valid) {
      return { ...r, band: { y0: band.y0, y1: band.y1, x0: band.x0, len: band.len } };
    }
  }
  return null;
}

function* orientations(img) {
  yield [0, img];
  yield [180, rotate180(img)];
  yield [90, rotate90(img)];
  yield [270, rotate90(rotate180(img))];
}

/** Locate and decode the probe row. Returns null when no valid probe is found. */
export function findProbe(img, { maxRows = 600 } = {}) {
  for (const [rotation, rotated] of orientations(img)) {
    if (process.env.LATENCY_DEBUG) console.error('[debug] try rotation ' + rotation);
    const r = findProbeOnce({ ...rotated, maxRows });
    if (r) return { ...r, rotation };
  }
  return null;
}

// ---------------------------------------------------------------------------
// adb helpers
// ---------------------------------------------------------------------------

function makeAdb(adbExe, serial) {
  return function adb(args, { timeoutMs = 60000 } = {}) {
    return new Promise((resolve, reject) => {
      const child = spawn(adbExe, ['-s', serial, ...args], { windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] });
      const out = [];
      const err = [];
      let timedOut = false;
      const timer = setTimeout(() => {
        timedOut = true;
        try { child.kill(); } catch { /* ignore */ }
      }, timeoutMs);
      child.stdout.on('data', (d) => out.push(d));
      child.stderr.on('data', (d) => err.push(d));
      child.on('error', (e) => { clearTimeout(timer); reject(e); });
      child.on('close', (code) => {
        clearTimeout(timer);
        resolve({
          code,
          timedOut,
          stdout: Buffer.concat(out),
          stderr: Buffer.concat(err).toString('latin1'),
        });
      });
    });
  };
}

function parseNs(str) {
  const m = /(\d{10,19})/.exec(str);
  if (!m) return null;
  return Number(BigInt(m[1])) / 1e6; // milliseconds (ns precision beyond ms irrelevant)
}

async function estimateClockOffset(adb, probes = 5) {
  const samples = [];
  for (let i = 0; i < probes; i++) {
    const t0 = Date.now();
    const r = await adb(['shell', 'date', '+%s%N'], { timeoutMs: 20000 });
    const t1 = Date.now();
    if (r.code !== 0 || r.timedOut) throw new Error('adb date failed: ' + r.stderr.trim());
    const deviceMs = parseNs(r.stdout.toString('latin1'));
    if (deviceMs == null) throw new Error('could not parse device clock output');
    const rtt = t1 - t0;
    samples.push({ deviceMs, t0, t1, rtt, offset: deviceMs - (t0 + t1) / 2 });
  }
  let best = samples[0];
  for (const s of samples) if (s.rtt < best.rtt) best = s;
  return { offsetMs: best.offset, rttMs: best.rtt, samples };
}

/** Split `exec-out` output into leading tablet timestamp ms, PNG buffer and tail ms. */
export function parseCapture(buf) {
  const nl = buf.indexOf(0x0a);
  if (nl < 0) throw new Error('capture output has no newline');
  let leadStr = buf.subarray(0, nl).toString('latin1').trim();
  let pngStart = nl + 1;
  if (buf[pngStart] === 0x0d) pngStart++; // tolerate CRLF
  if (buf.length < pngStart + 8) throw new Error('capture output too short');
  if (buf.readUInt32BE(pngStart) !== 0x89504e47) {
    const head = buf.subarray(0, Math.min(nl, 120)).toString('latin1');
    throw new Error('capture did not return a PNG (leading line: ' + JSON.stringify(leadStr.slice(0, 40)) + ', stdout head: ' + JSON.stringify(head.slice(0, 80)) + ')');
  }
  const leadMs = parseNs(leadStr);
  if (leadMs == null) throw new Error('bad leading tablet timestamp: ' + JSON.stringify(leadStr.slice(0, 60)));

  let end = buf.length;
  while (end > 0 && (buf[end - 1] === 0x0a || buf[end - 1] === 0x0d)) end--;
  let start = end;
  while (start > 0 && buf[start - 1] >= 48 && buf[start - 1] <= 57) start--;
  const tailStr = buf.subarray(start, end).toString('latin1');
  const tailMs = /^\d{10,19}$/.test(tailStr) ? parseNs(tailStr) : null;

  return { leadMs, tailMs, png: buf.subarray(pngStart) };
}

// ---------------------------------------------------------------------------
// Statistics
// ---------------------------------------------------------------------------

function percentile(sorted, p) {
  if (!sorted.length) return null;
  const idx = (sorted.length - 1) * p;
  const lo = Math.floor(idx);
  const hi = Math.ceil(idx);
  return sorted[lo] + (sorted[hi] - sorted[lo]) * (idx - lo);
}

function summarize(values) {
  if (!values.length) return { n: 0 };
  const sorted = [...values].sort((a, b) => a - b);
  const mean = values.reduce((a, v) => a + v, 0) / values.length;
  const variance = values.reduce((a, v) => a + (v - mean) ** 2, 0) / values.length;
  return {
    n: values.length,
    min: sorted[0],
    p10: percentile(sorted, 0.1),
    median: percentile(sorted, 0.5),
    p90: percentile(sorted, 0.9),
    max: sorted[sorted.length - 1],
    mean,
    stdev: Math.sqrt(variance),
  };
}

function fmt(x, d = 2) {
  return x == null || Number.isNaN(x) ? 'n/a' : x.toFixed(d);
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

const USAGE = `Usage: node measure.mjs [options]

  --label <name>     label for the output file (default: run)
  --n <count>        number of samples (default: 30)
  --serial <serial>  adb device serial (default: ${DEFAULT_SERIAL})
  --adb <path>       adb executable (default: adb)
  --interval <ms>    pause between samples (default: 150)
  --out <file>       output JSON path (default: <repo>/rea/latency-<label>.json)
  -h, --help         show this help
`;

function parseArgs(argv) {
  const opts = { label: 'run', n: 30, serial: DEFAULT_SERIAL, adb: 'adb', interval: 150, out: null };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--label') opts.label = argv[++i];
    else if (a === '--n') opts.n = Number(argv[++i]);
    else if (a === '--serial') opts.serial = argv[++i];
    else if (a === '--adb') opts.adb = argv[++i];
    else if (a === '--interval') opts.interval = Number(argv[++i]);
    else if (a === '--out') opts.out = argv[++i];
    else if (a === '-h' || a === '--help') { console.log(USAGE); process.exit(0); }
    else throw new Error('unknown argument: ' + a);
  }
  if (!Number.isFinite(opts.n) || opts.n < 1) throw new Error('--n must be >= 1');
  if (!Number.isFinite(opts.interval) || opts.interval < 0) throw new Error('--interval must be >= 0');
  if (opts.label == null || opts.label === '') throw new Error('--label must not be empty');
  return opts;
}

function latencyFor(capturePcMs, displayedU32) {
  const captureMod = ((Math.floor(capturePcMs) % MOD32) + MOD32) % MOD32;
  let diff = (captureMod - displayedU32) % MOD32;
  if (diff < 0) diff += MOD32;
  return diff > MOD32 / 2 ? diff - MOD32 : diff;
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const adb = makeAdb(opts.adb, opts.serial);
  const outPath = opts.out
    ? path.resolve(opts.out)
    : path.join(REPO_ROOT, 'rea', 'latency-' + opts.label.replace(/[^\w.-]+/g, '_') + '.json');

  // Connectivity check.
  const dev = await adb(['devices'], { timeoutMs: 20000 });
  const deviceListed = dev.stdout.toString('latin1').split(/\r?\n/).some((l) => {
    const m = /^(\S+)\s+device\s*$/.exec(l.trim());
    return m && m[1] === opts.serial;
  });
  if (!deviceListed) {
    throw new Error('device ' + opts.serial + ' not found via adb:\n' + dev.stdout.toString('latin1') + dev.stderr);
  }
  let deviceSize = null;
  try {
    const wm = await adb(['shell', 'wm', 'size'], { timeoutMs: 15000 });
    const m = /(\d+)x(\d+)/.exec(wm.stdout.toString('latin1'));
    if (m) deviceSize = { width: Number(m[1]), height: Number(m[2]) };
  } catch { /* optional */ }

  console.log('label:  ' + opts.label);
  console.log('device: ' + opts.serial + (deviceSize ? '  (wm size ' + deviceSize.width + 'x' + deviceSize.height + ')' : ''));
  console.log('probe:  ' + path.join(HERE, 'probe.html') + '  -> run it fullscreen (F11) on the streamed monitor');
  console.log('');

  const offset = await estimateClockOffset(adb, 5);
  console.log('clock offset (tablet - PC): ' + fmt(offset.offsetMs, 1) + ' ms   (min RTT ' + offset.rttMs + ' ms over ' + offset.samples.length + ' probes)');
  console.log('');

  const samples = [];
  const latencies = [];
  const absoluteLatencies = [];
  const startedAt = new Date().toISOString();

  for (let i = 1; i <= opts.n; i++) {
    const row = { index: i, ok: false };
    try {
      const r = await adb(['exec-out', CAPTURE_CMD], { timeoutMs: 60000 });
      if (r.code !== 0 || r.timedOut) throw new Error('adb exec-out failed' + (r.timedOut ? ' (timeout)' : '') + ': ' + r.stderr.trim());
      const cap = parseCapture(r.stdout);
      row.tabletLeadMs = cap.leadMs;
      row.tabletTailMs = cap.tailMs;
      if (cap.tailMs != null) row.screencapMs = cap.tailMs - cap.leadMs;
      row.capturePcMs = cap.leadMs - offset.offsetMs;

      const img = decodePng(cap.png);
      row.image = { width: img.w, height: img.fullHeight };
      const probe = findProbe(img, { maxRows: 600 });
      if (!probe) throw new Error('probe row not found or parity/geometry check failed');

      row.ok = true;
      row.displayed = probe.value;                       // uint32
      row.displayedHex = '0x' + probe.value.toString(16).toUpperCase().padStart(8, '0');
      row.latencyMs = latencyFor(row.capturePcMs, probe.value);
      row.absoluteLatencyMs = Math.abs(row.latencyMs);
      row.parityOk = probe.parityOk;
      row.rotation = probe.rotation;
      row.geometry = {
        x0: probe.x0,
        y: probe.y,
        blockPx: Number(probe.b.toFixed(3)),
        whiteLum: Number(probe.whiteLum.toFixed(1)),
        blackLum: Number(probe.blackLum.toFixed(1)),
      };
      if (row.latencyMs > -1000 && row.latencyMs < 10000) {
        latencies.push(row.latencyMs);
        absoluteLatencies.push(row.absoluteLatencyMs);
      }

      console.log(
        '[' + String(i).padStart(2) + '/' + opts.n + '] ' +
        (row.ok
          ? 'rel ' + String(row.latencyMs.toFixed(1)).padStart(8) + ' ms' +
            '  abs ' + String(row.absoluteLatencyMs.toFixed(1)).padStart(8) + ' ms'
          : '   FAILED') +
        '  value=' + row.displayedHex +
        '  block=' + row.geometry.blockPx.toFixed(1) + 'px' +
        '  screencap=' + (row.screencapMs != null ? row.screencapMs.toFixed(0) + 'ms' : 'n/a')
      );
    } catch (err) {
      row.error = err.message;
      console.log('[' + String(i).padStart(2) + '/' + opts.n + ']    FAILED  ' + err.message);
    }
    samples.push(row);
    if (i < opts.n) await sleep(opts.interval);
  }

  const summary = summarize(latencies);
  const absoluteSummary = summarize(absoluteLatencies);
  const screencapSummary = summarize(samples.filter((s) => s.screencapMs != null).map((s) => s.screencapMs));
  const okCount = samples.filter((s) => s.ok).length;

  console.log('');
  if (summary.n) {
    // Signed offset relative to the measurement baseline; negative is faster.
    console.log('latency ms (n=' + summary.n + '/' + opts.n + '): min ' + fmt(summary.min, 1) +
      '  p10 ' + fmt(summary.p10, 1) +
      '  median ' + fmt(summary.median, 1) +
      '  p90 ' + fmt(summary.p90, 1) +
      '  max ' + fmt(summary.max, 1) +
      '  mean ' + fmt(summary.mean, 1) +
      '  stdev ' + fmt(summary.stdev, 1));
    console.log('absolute latency ms (positive, n=' + absoluteSummary.n + '/' + opts.n + '): min ' + fmt(absoluteSummary.min, 1) +
      '  median ' + fmt(absoluteSummary.median, 1) +
      '  p90 ' + fmt(absoluteSummary.p90, 1) +
      '  max ' + fmt(absoluteSummary.max, 1) +
      '  mean ' + fmt(absoluteSummary.mean, 1) +
      '  stdev ' + fmt(absoluteSummary.stdev, 1));
  } else {
    console.log('no successful samples');
  }
  console.log('offset used: ' + fmt(offset.offsetMs, 1) + ' ms (tablet - PC)');
  if (screencapSummary.n) {
    console.log('screencap command: median ' + fmt(screencapSummary.median, 0) + ' ms (mostly PNG encode + USB transfer; not subtracted)');
  }

  const result = {
    label: opts.label,
    serial: opts.serial,
    deviceSize,
    tool: 'planetdesk/tools/latency/measure.mjs',
    probeFile: path.join(HERE, 'probe.html'),
    startedAt,
    finishedAt: new Date().toISOString(),
    clockOffset: {
      offsetMs: offset.offsetMs,
      rttMs: offset.rttMs,
      probes: offset.samples.map((s) => ({ offsetMs: s.offset, rttMs: s.rtt })),
    },
    summary: { ...summary, okSamples: okCount, totalSamples: opts.n },
    absoluteSummary,
    screencapSummary,
    samples,
    notes: [
      'Displayed value is floor(performance.timeOrigin + performance.now()) mod 2^32, 1 ms resolution.',
      'latency = tablet capture timestamp mapped into PC clock - displayed time.',
      'latencyMs is a signed offset relative to the measurement baseline (negative = lower latency). absoluteLatencyMs = |latencyMs| reports the same interval as positive milliseconds; both share the clock-offset and screencap bias below.',
      'The tablet timestamp is taken immediately before screencap in the same shell. screencap command startup happens after that timestamp, so latency is slightly underestimated. screencapSummary shows the full command duration (mostly PNG encoding and USB transfer; not subtracted).',
      'Clock offset is estimated once from min-RTT of 5 adb date probes; asymmetry of adb round trips adds a few ms of uncertainty.',
      'The captured frame shows the newest frame the stream client has decoded, so this measures encode + transport + decode + client compositing latency. Client-to-panel scanout and panel response are not observable this way.',
    ],
  };

  mkdirSync(path.dirname(outPath), { recursive: true });
  writeFileSync(outPath, JSON.stringify(result, null, 2) + '\n', 'utf8');
  console.log('wrote ' + outPath);
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  main().catch((err) => {
    console.error('error: ' + (err && err.message ? err.message : err));
    process.exit(1);
  });
}
