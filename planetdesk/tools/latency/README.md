# Camera-free glass-to-glass latency measurement

Measures how long a frame takes to go from the PC (probe drawn) to the tablet
(screenshot of the stream client). No camera is used: the PC renders its clock
as large black/white blocks, the tablet's framebuffer is captured with `adb`,
and the displayed timestamp is decoded from the screenshot.

Run it under the same conditions to compare builds with the exact same method.

```
probe.html    the page shown fullscreen on the streamed PC monitor
measure.mjs   drives adb, takes screenshots, decodes the row, reports latency
selftest.mjs  generates synthetic PNGs and checks the decoder (no tablet needed)
```

## Requirements

- Node.js 18+ (built-in modules only, no `npm install`)
- `adb` on `PATH`, tablet connected and authorized (`adb devices`)
- Default serial `T81164GB23502452816`; override with `--serial`

## Steps

1. **Open the probe on the streamed PC monitor.**
   Open `file://C:/Users/HoPollo/Documents/dev/PlanetDesk/planetdesk/tools/latency/probe.html`
   (paste it in the browser address bar) in the PC browser on the monitor
   that is being streamed, then press **F11** (or click the page) to go
   fullscreen. The page paints the current PC time every animation frame as a
   row of large blocks at the top-left. Keep it untouched while measuring.

2. **Connect the tablet.**
   Start the PC host and connect the tablet app.
   Let the remote view fill the screen; make sure the probe's top-left row is
   visible (no app toolbar/overlay covering it). Avoid rotating the tablet
   mid-run.

3. **Run the measurement.**
   ```
   cd planetdesk/tools/latency
   node measure.mjs --label planetdesk --n 30
   ```
   Repeat with a different label to keep runs apart:
   ```
   node measure.mjs --label baseline --n 30
   ```
   Other options: `--serial`, `--adb`, `--interval <ms>`, `--out <file>`.

4. **Read the results.**
   Each run writes `rea/latency-<label>.json` (per-sample values plus summary)
   and prints per-sample lines plus two summaries:
   - `latency ms`: the existing signed offset relative to the measurement
     baseline (negative = lower latency, i.e. faster). Includes
     `min / p10 / median / p90 / max / mean / stdev`.
   - `absolute latency ms`: the same interval expressed as positive
     milliseconds, with `min / median / p90 / max / mean / stdev`.

   Compare **median** and **p90** between the two labels. Use the absolute
   numbers when you want a positive end-to-end figure; use the signed offsets
   when comparing runs against the baseline convention. Run each app a few
   times and look at run-to-run spread before drawing conclusions.

## What the probe looks like

One row of 39 cells, 16-40 css px blocks, at the top-left:

```
[W][W][B guard] [32 data bits, MSB first] [P parity] [B guard][W][W]
```

The value is `floor(performance.timeOrigin + performance.now()) mod 2^32`
(milliseconds). The two white cells at each end let the decoder measure the
block size in screenshot pixels, so scaling and letterboxing are handled. The
even-parity cell lets it reject corrupted decodes. The decimal and hex value is
also drawn below the row for humans; the decoder ignores it.

`measure.mjs` tries the screenshot at 0, 90, 180 and 270 degrees, so a tablet
whose display rotation differs from the page still works.

## How latency is computed

1. Estimate the tablet-to-PC clock offset (`adb shell date +%s%N` bracketed by
   PC `Date.now()`, best of 5 by lowest RTT).
2. For each sample run
   `date +%s%N; screencap -p; date +%s%N` in one `adb exec-out`. The leading
   line is the tablet timestamp just before the framebuffer grab; the trailing
   line is used only to report how long `screencap` took.
3. Decode the PNG, locate the row, read the displayed PC time.
4. `latency = (capture_timestamp mapped into PC clock) - displayed_time`,
   computed modulo 2^32. This signed value is the **relative** number:
   negative means the displayed frame is ahead of the capture timestamp
   (shorter latency).
5. `absolute latency = |relative latency|`, reported as positive
   milliseconds. It is the same interval, not a separately calibrated
   measurement.

Both numbers appear in the console summary and in the JSON
(`summary` and `absoluteSummary`). Per sample, the JSON stores `latencyMs`
(signed) and `absoluteLatencyMs` (positive).

## Accuracy limitations

- **1 ms quantization.** The displayed value is integer milliseconds.
- **Relative vs absolute.** Both numbers come from the same capture timestamp
  and displayed value, so they carry the same clock-offset and screencap bias.
  The absolute number is the magnitude of the signed offset, not an
  independent ground-truth photon-to-photon measurement.
- **Clock offset error.** The offset is estimated once, from the lowest-RTT of
  5 adb round trips. USB/adb scheduling asymmetry adds a few ms of uncertainty;
  the tablet's own clock may drift or be NTP-stepped during a run (a single
  outlier is possible).
- **Screencap startup bias.** The tablet timestamp is taken before `screencap`
  starts. Process startup plus the first framebuffer read happens *after* that
  timestamp, so reported latency is slightly **underestimated** by that amount
  (tens of ms). The whole command including PNG encoding and USB transfer took
  about 0.7 s on the test tablet; the JSON records this in `screencapSummary`
  but it is not subtracted from the result.
- **What counts as glass.** The screenshot shows what the tablet compositor has,
  i.e. after network, decode and client compositing. The client-to-panel
  scanout and panel response are not observable this way (typically one extra
  frame plus panel latency). Results therefore are a lower bound on true
  photon-to-photon latency, but a consistent one across apps.
- **Frame freshness.** If the encoder repeats or drops frames, the captured
  frame may be older than the newest probe value; sampling many frames captures
  the pipeline distribution, not one deterministic path.
- **Legibility.** Extremely aggressive scaling that shrinks blocks below
  ~4-8 px, heavy motion blur, or overlays covering the row will make decoding
  fail (`probe row not found`). The row is deliberately huge to avoid this.
  Do not put the browser/tablet UI over the top-left area.
- **Offset + screencap noise dominate** at low latencies; differences below
  roughly 10-15 ms between two apps should be treated as noise unless seen
  consistently across runs.

## Self-test (no tablet required)

```
node selftest.mjs
```

It encodes synthetic screenshots (all PNG filter types, letterboxed and
fractional scaling, blur + noise, 90-degree rotation, parity corruption) and
checks that the decoder recovers the exact timestamp and rejects corrupted or
blank images.

## Troubleshooting

- `device ... not found`: run `adb devices`, accept the debugging prompt.
- `probe row not found or parity/geometry check failed`: the probe is not
  visible in the screenshot. Check F11, that the stream client is showing the
  probe monitor, and grab a manual screenshot:
  `adb exec-out screencap -p > shot.png` and look at its top-left corner.
- Dark/blank screenshots: keep the tablet awake and the remote session in the
  foreground.
- Set `LATENCY_DEBUG=1` for per-band decoder diagnostics.
