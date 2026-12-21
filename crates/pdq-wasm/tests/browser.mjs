#!/usr/bin/env node
// Runs real end-to-end checks against the compiled wasm-pack browser bundle
// inside a real headless Chromium instance.
//
// Usage:
//   cd crates/pdq-wasm && wasm-pack build --target web --release
//   node crates/pdq-wasm/tests/browser.mjs

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..", "..", "..");
const pkgDir = path.resolve(__dirname, "..", "pkg");
const fixturesDir = path.resolve(repoRoot, "tests", "fixtures");

if (!fs.existsSync(path.join(pkgDir, "pdq_wasm.js"))) {
  console.error(
    `Missing ${path.join(pkgDir, "pdq_wasm.js")}. Run "wasm-pack build --target web" in crates/pdq-wasm first.`,
  );
  process.exit(1);
}

function findChromeBinary() {
  if (process.env.CHROME_BIN && fs.existsSync(process.env.CHROME_BIN)) {
    return process.env.CHROME_BIN;
  }

  // Check Playwright's cached Chromium installations first.
  const pwCacheDirs = [
    path.join(os.homedir(), "Library", "Caches", "ms-playwright"),
    path.join(os.homedir(), ".cache", "ms-playwright"),
  ];
  for (const cacheDir of pwCacheDirs) {
    if (!fs.existsSync(cacheDir)) continue;
    const entries = fs
      .readdirSync(cacheDir)
      .filter((name) => name.startsWith("chromium-"))
      .sort()
      .reverse();
    for (const entry of entries) {
      const candidates = [
        path.join(
          cacheDir,
          entry,
          "chrome-mac-arm64",
          "Google Chrome for Testing.app",
          "Contents",
          "MacOS",
          "Google Chrome for Testing",
        ),
        path.join(
          cacheDir,
          entry,
          "chrome-mac-x64",
          "Google Chrome for Testing.app",
          "Contents",
          "MacOS",
          "Google Chrome for Testing",
        ),
        path.join(cacheDir, entry, "chrome-linux", "chrome"),
        path.join(cacheDir, entry, "chrome-linux64", "chrome"),
      ];
      for (const candidate of candidates) {
        if (fs.existsSync(candidate)) return candidate;
      }
    }
  }

  const systemCandidates = [
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/usr/bin/google-chrome",
  ];
  for (const candidate of systemCandidates) {
    if (fs.existsSync(candidate)) return candidate;
  }

  throw new Error(
    "No Chromium/Chrome binary found. Set CHROME_BIN or install Chromium/Playwright.",
  );
}

const MIME_TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".wasm": "application/wasm",
  ".pdf": "application/pdf",
};

function buildOversizedImagePdf() {
  const width = 400;
  const height = 300;
  const pixels = Buffer.alloc(width * height * 3);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const idx = (y * width + x) * 3;
      pixels[idx] = Math.floor((x * 255) / width);
      pixels[idx + 1] = Math.floor((y * 255) / height);
      pixels[idx + 2] = ((x ^ y) * 7) & 0xff;
    }
  }

  const content = Buffer.from("q 72 0 0 54 36 700 cm /Im0 Do Q", "ascii");
  const objects = [
    Buffer.from("1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n", "ascii"),
    Buffer.from("2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n", "ascii"),
    Buffer.from(
      "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
      "ascii",
    ),
    Buffer.concat([
      Buffer.from(
        `4 0 obj\n<< /Type /XObject /Subtype /Image /Width ${width} /Height ${height} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length ${pixels.length} >>\nstream\n`,
        "ascii",
      ),
      pixels,
      Buffer.from("\nendstream\nendobj\n", "ascii"),
    ]),
    Buffer.concat([
      Buffer.from(`5 0 obj\n<< /Length ${content.length} >>\nstream\n`, "ascii"),
      content,
      Buffer.from("\nendstream\nendobj\n", "ascii"),
    ]),
  ];

  const chunks = [Buffer.from("%PDF-1.5\n", "ascii")];
  const offsets = [0];
  let offset = chunks[0].length;
  for (const obj of objects) {
    offsets.push(offset);
    chunks.push(obj);
    offset += obj.length;
  }

  const xrefOffset = offset;
  let xref = `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  for (let i = 1; i < offsets.length; i++) {
    xref += `${String(offsets[i]).padStart(10, "0")} 00000 n \n`;
  }
  xref += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
  chunks.push(Buffer.from(xref, "ascii"));
  return Buffer.concat(chunks);
}

const oversizedImagePdf = buildOversizedImagePdf();

const HARNESS_HTML = `<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>pdq-wasm browser test</title></head>
<body>
<script type="module">
import init, {
  version,
  pageCount,
  pageDimensions,
  readOutlineJson,
  fingerprintPagesJson,
  extractTextJson,
  renderPages,
  split,
  splitPages,
  merge,
  optimize,
} from "/pkg/pdq_wasm.js";

function assert(condition, message) {
  if (!condition) {
    throw new Error("Assertion failed: " + message);
  }
}

async function fetchPdf(name) {
  const res = await fetch("/fixtures/" + name);
  assert(res.ok, "failed to fetch fixture " + name + " (" + res.status + ")");
  return new Uint8Array(await res.arrayBuffer());
}

async function run() {
  const results = [];
  const check = async (name, fn) => {
    const start = performance.now();
    await fn();
    results.push({ name, ms: Math.round((performance.now() - start) * 10) / 10 });
  };

  await check("init", async () => {
    await init();
    assert(typeof version() === "string" && version().length > 0, "version() must be non-empty");
  });

  const elevenPages = await fetchPdf("11-pages.pdf");
  const textSimple = await fetchPdf("text-simple.pdf");
  const textAnnotations = await fetchPdf("text-annotations.pdf");
  const encrypted = await fetchPdf("user-password.pdf");

  await check("pageCount (fast, strict, encrypted)", async () => {
    assert(pageCount(elevenPages) === 11, "default fast count must be 11");
    assert(pageCount(elevenPages, false) === 11, "explicit fast count must be 11");
    assert(pageCount(elevenPages, true) === 11, "strict count must be 11");
    assert(pageCount(encrypted, true, "user") > 0, "encrypted count with password must succeed");
    let threw = false;
    try {
      pageCount(encrypted, true);
    } catch {
      threw = true;
    }
    assert(threw, "encrypted count without password must throw");
  });

  await check("pageDimensions", async () => {
    const dims = pageDimensions(elevenPages);
    assert(Array.isArray(dims) && dims.length === 11, "expected 11 page dimensions");
    assert(dims[0].width > 0 && dims[0].height > 0, "page 1 dimensions must be positive");
    assert([0, 90, 180, 270].includes(dims[0].rotation), "rotation must be normalized");
  });

  await check("readOutlineJson", async () => {
    const outline = JSON.parse(readOutlineJson(elevenPages));
    assert(outline.pages === 11, "outline.pages must be 11");
    assert(Array.isArray(outline.outline), "outline.outline must be an array");
  });

  await check("fingerprintPagesJson", async () => {
    const fp = JSON.parse(fingerprintPagesJson(elevenPages, "1-2"));
    assert(typeof fp.version === "string" && fp.version.length > 0, "version must be set");
    assert(fp.pages.length === 2, "expected 2 fingerprinted pages");
    assert(fp.pages[0].page === 1 && /^[0-9a-f]{64}$/.test(fp.pages[0].fingerprint), "page 1 sha256 hex");
    assert(fp.pages[1].page === 2 && /^[0-9a-f]{64}$/.test(fp.pages[1].fingerprint), "page 2 sha256 hex");
  });

  await check("extractTextJson (simple + annotations toggle)", async () => {
    const pages = JSON.parse(extractTextJson(textSimple));
    assert(pages.length === 1, "text-simple has 1 page");
    const joined = pages[0].runs.map((r) => r.text).join(" ");
    assert(joined.length > 0, "expected extracted text from text-simple.pdf");

    const withAnnots = JSON.parse(extractTextJson(textAnnotations, null, null, true));
    const withoutAnnots = JSON.parse(extractTextJson(textAnnotations, null, null, false));
    const withCount = withAnnots[0].runs.length;
    const withoutCount = withoutAnnots[0].runs.length;
    assert(withCount > withoutCount, "annotations=true should extract more runs than annotations=false");
  });

  await check("renderPages + browser PNG decode", async () => {
    const rendered = renderPages(textSimple, "1", 72);
    assert(rendered.length === 1, "expected 1 rendered page");
    const page = rendered[0];
    assert(page.page === 1, "expected page 1");
    assert(page.width > 0 && page.height > 0, "rendered dimensions must be positive");
    assert(page.png instanceof Uint8Array && page.png.length > 8, "png must be a Uint8Array");
    assert(
      page.png[0] === 0x89 && page.png[1] === 0x50 && page.png[2] === 0x4e && page.png[3] === 0x47,
      "PNG magic bytes must match",
    );
    const bitmap = await createImageBitmap(new Blob([page.png], { type: "image/png" }));
    assert(bitmap.width === page.width && bitmap.height === page.height, "decoded PNG bitmap size must match");
    bitmap.close();
  });

  await check("split + splitPages + merge round-trip", async () => {
    const parts = split(elevenPages, ["1-2", "10-11"]);
    assert(parts.length === 2, "expected 2 split outputs");
    assert(pageCount(parts[0].pdf, true) === 2, "first split part must have 2 pages");
    assert(pageCount(parts[1].pdf, true) === 2, "second split part must have 2 pages");

    const chunks = splitPages(elevenPages, 4);
    assert(chunks.length === 3, "11 pages / 4 per file = 3 chunks");
    assert(pageCount(chunks[0].pdf, true) === 4, "chunk 0 has 4 pages");
    assert(pageCount(chunks[1].pdf, true) === 4, "chunk 1 has 4 pages");
    assert(pageCount(chunks[2].pdf, true) === 3, "chunk 2 has 3 pages");

    const mergedWhole = merge([{ pdf: parts[0].pdf }, { pdf: parts[1].pdf }]);
    assert(mergedWhole instanceof Uint8Array, "merge must return Uint8Array");
    assert(pageCount(mergedWhole, true) === 4, "merged whole PDF must have 4 pages");

    const mergedRanged = merge([
      { pdf: parts[0].pdf, ranges: ["1"] },
      { pdf: parts[1].pdf, ranges: ["2"] },
    ]);
    assert(pageCount(mergedRanged, true) === 2, "merged ranged PDF must have 2 pages");
  });

  await check("optimize (shrink image PDF, no-op guard, invalid options)", async () => {
    const res = await fetch("/generated/oversized-image.pdf");
    assert(res.ok, "failed to fetch generated oversized-image.pdf");
    const oversized = new Uint8Array(await res.arrayBuffer());

    const opt = optimize(oversized, 150, 80);
    assert(opt.pdf instanceof Uint8Array, "optimize().pdf must be a Uint8Array");
    assert(opt.report.keptOriginal === false, "oversized image PDF should be optimized");
    assert(opt.report.imagesTotal === 1, "expected 1 total image");
    assert(opt.report.imagesOptimized === 1, "expected 1 optimized image");
    assert(opt.report.imagesSkipped === 0, "expected 0 skipped images");
    assert(opt.report.smasksResized === 0, "expected 0 resized smasks");
    assert(opt.report.inputBytes === oversized.length, "inputBytes must match input length");
    assert(opt.report.outputBytes === opt.pdf.length, "outputBytes must match output length");
    assert(opt.pdf.length < oversized.length, "optimized PDF must be smaller than input");
    assert(
      opt.report.savedBytes === oversized.length - opt.pdf.length,
      "savedBytes must equal inputBytes - outputBytes",
    );
    assert(opt.report.savedPercent > 0, "savedPercent must be positive");
    assert(pageCount(opt.pdf, true) === 1, "optimized PDF must remain a valid 1-page PDF");

    const renderedOpt = renderPages(opt.pdf, "1", 72);
    assert(renderedOpt.length === 1, "optimized PDF must render cleanly");
    const bitmap = await createImageBitmap(new Blob([renderedOpt[0].png], { type: "image/png" }));
    assert(bitmap.width > 0 && bitmap.height > 0, "rendered optimized PDF bitmap must be valid");
    // At 72 DPI the gradient starts at (36, 38) from the top left.
    // Its upper right has high red and low green even after JPEG compression.
    const ctx = new OffscreenCanvas(1, 1).getContext("2d");
    ctx.drawImage(bitmap, 36 + 60, 38 + 10, 1, 1, 0, 0, 1, 1);
    const [red, green] = ctx.getImageData(0, 0, 1, 1).data;
    assert(red > 160 && green < 100, "optimized gradient changed color: R=" + red + " G=" + green);
    bitmap.close();

    const noop = optimize(textSimple);
    assert(noop.report.keptOriginal === true, "text-only PDF should keep original");
    assert(noop.pdf.length === textSimple.length, "no-op optimize must preserve original length");

    for (const [label, args] of [
      ["dpi below min", [10]],
      ["negative dpi", [-1]],
      ["fractional dpi", [150.5]],
      ["quality above u8 max (300)", [200, 300]],
      ["quality 256", [200, 256]],
      ["fractional quality", [200, 80.5]],
    ]) {
      let threw = false;
      try {
        optimize(textSimple, ...args);
      } catch {
        threw = true;
      }
      assert(threw, "invalid optimize option (" + label + ") must throw");
    }
  });

  return { ok: true, version: version(), results };
}

run()
  .then((payload) =>
    fetch("/__result", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(payload),
    }),
  )
  .catch((err) =>
    fetch("/__result", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        ok: false,
        error: err && err.stack ? err.stack : String(err),
      }),
    }),
  );
</script>
</body>
</html>
`;

let resolveResult;
const resultPromise = new Promise((resolve) => {
  resolveResult = resolve;
});

const server = http.createServer((req, res) => {
  const url = new URL(req.url, "http://127.0.0.1");

  if (req.method === "POST" && url.pathname === "/__result") {
    let body = "";
    req.setEncoding("utf8");
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      res.writeHead(204);
      res.end();
      try {
        resolveResult(JSON.parse(body));
      } catch (err) {
        resolveResult({ ok: false, error: `Invalid result JSON: ${err}` });
      }
    });
    return;
  }

  if (url.pathname === "/") {
    res.writeHead(200, { "content-type": MIME_TYPES[".html"] });
    res.end(HARNESS_HTML);
    return;
  }

  if (url.pathname === "/generated/oversized-image.pdf") {
    res.writeHead(200, { "content-type": MIME_TYPES[".pdf"] });
    res.end(oversizedImagePdf);
    return;
  }

  let filePath = null;
  if (url.pathname.startsWith("/pkg/")) {
    filePath = path.join(pkgDir, path.basename(url.pathname));
  } else if (url.pathname.startsWith("/fixtures/")) {
    filePath = path.join(fixturesDir, path.basename(url.pathname));
  }

  if (!filePath || !fs.existsSync(filePath)) {
    res.writeHead(404);
    res.end("Not found");
    return;
  }

  const ext = path.extname(filePath);
  res.writeHead(200, { "content-type": MIME_TYPES[ext] || "application/octet-stream" });
  fs.createReadStream(filePath).pipe(res);
});

await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
const { port } = server.address();
const chromeBin = findChromeBinary();

const browser = spawn(
  chromeBin,
  [
    "--headless=new",
    "--disable-gpu",
    "--no-sandbox",
    "--disable-dev-shm-usage",
    "--disable-background-networking",
    `http://127.0.0.1:${port}/`,
  ],
  { stdio: ["ignore", "pipe", "pipe"] },
);

let browserStderr = "";
browser.stderr.on("data", (chunk) => {
  browserStderr += chunk.toString();
});

const timeout = setTimeout(() => {
  resolveResult({
    ok: false,
    error: `Timed out waiting for browser test result.\nChromium stderr:\n${browserStderr}`,
  });
}, 30_000);

const result = await resultPromise;
clearTimeout(timeout);
browser.kill("SIGTERM");
server.close();

if (!result.ok) {
  console.error("Browser WASM test FAILED:\n", result.error);
  process.exit(1);
}

console.log(`pdq-wasm v${result.version} browser test passed in Chromium:`);
for (const entry of result.results) {
  console.log(`  ok  ${entry.name} (${entry.ms} ms)`);
}
