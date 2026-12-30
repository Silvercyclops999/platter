// How quick the phone layout feels with a big library, against the browser mock.
//
//   node scripts/measure-speed.mjs [--albums 3000] [--slow 4] [--rounds 3] [--json out.json] [--live]
//   (--live prints each number as it comes; set CHROME=<path> to use an already installed Chromium)
//
// Builds the app the way a release is built (minified, React's production
// build) but with the mock library in place of the core, then taps through it
// on an emulated phone with the processor slowed down `--slow` times. The
// numbers are for comparing one version with another, not for guessing what a
// real phone does: that's what Settings > App > Speed on this device is for.
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { build, preview } from "vite";
import { chromium } from "playwright-core";

const arg = (name, def) => {
  const i = process.argv.indexOf(`--${name}`);
  return i > 0 ? process.argv[i + 1] : def;
};
const albums = Number(arg("albums", "3000"));
const slow = Number(arg("slow", "4"));
const rounds = Number(arg("rounds", "3"));
const out = arg("json", "");

const dir = mkdtempSync(path.join(tmpdir(), "platter-speed-"));
await build({
  logLevel: "error",
  // The mock is only left out of a real release build.
  define: { "import.meta.env.PROD": "false" },
  build: { outDir: dir, emptyOutDir: true, reportCompressedSize: false, chunkSizeWarningLimit: 9999 },
});
const server = await preview({ logLevel: "error", build: { outDir: dir }, preview: { port: 1471, strictPort: true } });
const base = "http://localhost:1471";

const browser = await chromium.launch(process.env.CHROME ? { executablePath: process.env.CHROME } : {});

// One small picture for every cover: what's measured is the app, not the decoder.
const PIXEL = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==", "base64");

const results = {};
const note = (name, value) => {
  (results[name] ??= []).push(value);
  if (process.argv.includes("--live")) console.log(`${name.padEnd(48)} ${value.toFixed(1)}`);
};

/** Times one tap: from the click until `done` is on the page and drawn, and the longest the page froze on the way. */
async function tap(page, name, click, done) {
  const r = await page.evaluate(
    async ([click, done]) => {
      const el = document.querySelector(click);
      if (!el) return { missing: click };
      const longs = [];
      const po = new PerformanceObserver((l) => l.getEntries().forEach((e) => longs.push(e.duration)));
      po.observe({ type: "longtask" });
      const start = performance.now();
      el.click();
      await new Promise((resolve, reject) => {
        const look = () => {
          if (document.querySelector(done)) requestAnimationFrame(() => setTimeout(resolve, 0));
          else if (performance.now() - start > 15_000) reject(new Error(`never came: ${done}`));
          else requestAnimationFrame(look);
        };
        look();
      });
      const ms = performance.now() - start;
      await new Promise((r) => setTimeout(r, 700));
      po.disconnect();
      return { ms, longest: Math.max(0, ...longs) };
    },
    [click, done],
  );
  if (r.missing) throw new Error(`nothing to tap: ${r.missing}`);
  note(`${name} (ms)`, r.ms);
  note(`${name}, longest freeze (ms)`, r.longest);
}

/** Scrolls the page showing for a while and counts the frames that came late. */
async function scroll(page, name, selector, px = 90, frames = 120) {
  const r = await page.evaluate(
    async ([selector, px, frames]) => {
      const el = [...document.querySelectorAll(selector)].at(-1);
      const times = [];
      let last = performance.now();
      for (let i = 0; i < frames; i++) {
        el.scrollTop += px;
        const now = await new Promise((r) => requestAnimationFrame(() => r(performance.now())));
        times.push(now - last);
        last = now;
      }
      const late = times.filter((t) => t > 25).length;
      return { late: (100 * late) / times.length, worst: Math.max(...times), rows: document.querySelectorAll("*").length };
    },
    [selector, px, frames],
  );
  note(`${name}, late frames (%)`, r.late);
  note(`${name}, worst frame (ms)`, r.worst);
}

/** Page elements and memory after a clean-up. */
async function weigh(page, cdp, name) {
  await cdp.send("HeapProfiler.collectGarbage");
  const { metrics } = await cdp.send("Performance.getMetrics");
  const m = Object.fromEntries(metrics.map((x) => [x.name, x.value]));
  note(`${name}, memory (MB)`, m.JSHeapUsedSize / 1048576);
  note(`${name}, elements`, await page.evaluate(() => document.querySelectorAll("*").length));
}

/** Work done while nothing is touched, per second. */
async function idle(page, cdp, name, seconds = 5) {
  const read = async () => Object.fromEntries((await cdp.send("Performance.getMetrics")).metrics.map((x) => [x.name, x.value]));
  const a = await read();
  await page.waitForTimeout(seconds * 1000);
  const b = await read();
  note(`${name}, busy (ms per s)`, ((b.TaskDuration - a.TaskDuration) * 1000) / seconds);
  note(`${name}, style passes per s`, (b.RecalcStyleCount - a.RecalcStyleCount) / seconds);
}

for (let i = 0; i < rounds; i++) {
  const ctx = await browser.newContext({ viewport: { width: 393, height: 852 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true });
  const page = await ctx.newPage();
  page.on("pageerror", (e) => console.error("page error:", e.message));
  await page.route("http://art.localhost/**", (r) => r.fulfill({ status: 200, contentType: "image/png", body: PIXEL }));
  const cdp = await ctx.newCDPSession(page);
  await cdp.send("Performance.enable");
  await cdp.send("Emulation.setCPUThrottlingRate", { rate: slow });

  await page.goto(`${base}/?phone=1&latency=5&httpArt=1&albums=${albums}`);
  note("opening, Home showing (ms)", await page.evaluate(async () => {
    while (!document.querySelector(".ph-home .ph-shortcuts")) await new Promise((r) => requestAnimationFrame(r));
    await new Promise((r) => requestAnimationFrame(() => setTimeout(r, 0)));
    return performance.now();
  }));
  await page.waitForTimeout(2500);
  await weigh(page, cdp, "Home");
  await scroll(page, "Home scroll", ".ph-home", 12, 60);

  const tab = (n) => `.ph-tab:nth-child(${n})`;
  await tap(page, "open Library", tab(3), ".ph-library .ph-lib-row:not(.ph-lib-row--ghost)");
  await weigh(page, cdp, "Library");
  await scroll(page, "Library scroll", ".ph-library");
  await tap(page, "Library, Albums only", ".ph-library .ph-chip:nth-child(3)", ".ph-library .ph-chip.is-on");
  await tap(page, "Library as a grid", '.ph-library [aria-label="Show as a grid"]', ".ph-library .ph-lib-grid");
  await scroll(page, "Library grid scroll", ".ph-library");
  await tap(page, "Library back to a list", '.ph-library [aria-label="Show as a list"]', ".ph-library .ph-lib-list");
  await page.evaluate(() => (document.querySelector(".ph-library").scrollTop = 0));
  await page.waitForTimeout(200);
  await tap(page, "open an album", ".ph-library .ph-lib-list li:nth-child(4) .ph-lib-row", ".ph-album .ph-song");
  await tap(page, "back to Library", '.ph-album [aria-label="Back"]', '.ph-stack:not([data-moving]) .ph-layer:not(.is-parked) .ph-library');

  await tap(page, "open Search", tab(2), ".ph-search .ph-field__input");
  await page.evaluate(() => {
    window.__late = [];
    new PerformanceObserver((l) => l.getEntries().forEach((e) => window.__late.push(e.duration))).observe({ type: "longtask" });
  });
  await page.locator(".ph-search .ph-field__input").tap();
  await page.keyboard.type("amber rooms", { delay: 110 });
  await page.waitForSelector(".ph-search__results .ph-hit");
  await page.waitForTimeout(500);
  note("typing in Search, longest freeze (ms)", await page.evaluate(() => Math.max(0, ...window.__late)));
  note("typing in Search, frozen in all (ms)", await page.evaluate(() => window.__late.reduce((a, b) => a + b, 0)));

  await tap(page, "back to Home", tab(1), ".ph-layer:not(.is-under) .ph-home .ph-shortcuts");
  await tap(page, "Library again", tab(3), ".ph-library .ph-lib-row:not(.ph-lib-row--ghost)");
  // A song playing with nothing touched: what the battery pays for.
  await page.evaluate(() => document.querySelector(".ph-library .ph-lib-list li:nth-child(4) .ph-lib-row").click());
  await page.waitForSelector(".ph-album .ph-song");
  await page.waitForTimeout(600);
  await page.evaluate(() => document.querySelector(".ph-album .ph-song__main").click());
  await page.waitForTimeout(1500);
  await idle(page, cdp, "playing, untouched");
  await tap(page, "open Now playing", ".ph-mini__open", ".ph-np");
  await page.waitForTimeout(1000);
  await idle(page, cdp, "Now playing open");
  await weigh(page, cdp, "at the end");
  await ctx.close();
}
await browser.close();
await server.close();
rmSync(dir, { recursive: true, force: true });

const median = (v) => [...v].sort((a, b) => a - b)[Math.floor(v.length / 2)];
const table = Object.fromEntries(Object.entries(results).map(([k, v]) => [k, +median(v).toFixed(1)]));
for (const [k, v] of Object.entries(table)) console.log(`${k.padEnd(48)} ${v}`);
if (out) writeFileSync(out, JSON.stringify({ albums, slow, rounds, table, results }, null, 2));
process.exit(0);
