# `@meistrari/pdq`

WebAssembly bindings for [`pdq`](https://github.com/meistrari/pdq), compiled to `wasm32-unknown-unknown` via `wasm-bindgen` for running PDF operations directly in the browser on `Uint8Array` buffers.

## Install

```sh
npm install @meistrari/pdq
```

## Browser usage

```ts
import init, {
  extractTextJson,
  fingerprintPagesJson,
  merge,
  optimize,
  pageCount,
  pageDimensions,
  readOutlineJson,
  renderPages,
  split,
  splitPages,
} from "@meistrari/pdq";

await init();

const pdfBytes = new Uint8Array(await file.arrayBuffer());

const count = pageCount(pdfBytes); // fast count (or pass true for strict tree walk)
const dims = pageDimensions(pdfBytes);
const outline = JSON.parse(readOutlineJson(pdfBytes));
const fingerprints = JSON.parse(fingerprintPagesJson(pdfBytes, "1-3"));
const textPages = JSON.parse(extractTextJson(pdfBytes, "1-2"));
const rendered = renderPages(pdfBytes, "1", 150); // [{ page, width, height, png }]
const parts = split(pdfBytes, ["1-2", "3-z"]); // [{ index, pdf }]
const chunks = splitPages(pdfBytes, 5); // [{ index, pdf }]
const combined = merge([{ pdf: parts[0].pdf }, { pdf: parts[1].pdf, ranges: ["1"] }]);
const optimized = optimize(pdfBytes, 200, 85); // { pdf, report }
```

## Exported API

- `version(): string`
- `pageCount(input: Uint8Array, strict?: boolean, password?: string): number`
- `pageDimensions(input: Uint8Array, password?: string): PageDimensions[]`
- `readOutlineJson(input: Uint8Array, password?: string): string`
- `fingerprintPagesJson(input: Uint8Array, pages?: string, password?: string): string`
- `extractTextJson(input: Uint8Array, pages?: string, password?: string, annotations?: boolean): string`
- `renderPages(input: Uint8Array, pages?: string, dpi?: number): RenderedPage[]`
- `split(input: Uint8Array, ranges: string[], password?: string): PdfBytesOutput[]`
- `splitPages(input: Uint8Array, pagesPerFile: number, password?: string): PdfBytesOutput[]`
- `merge(inputs: MergeInput[], password?: string): Uint8Array`
- `optimize(input: Uint8Array, dpi?: number, quality?: number, password?: string): OptimizeOutput`

## Building from source

```sh
rustup target add wasm32-unknown-unknown
wasm-pack build crates/pdq-wasm --target web --release --no-gitignore
node crates/pdq-wasm/scripts/prepare-pkg.mjs
```

After building `crates/pdq-wasm/pkg/`, run the headless Chromium test harness:

```sh
node crates/pdq-wasm/tests/browser.mjs
```
