# `pdq-wasm`

WebAssembly bindings for [`pdq`](../..), compiled to `wasm32-unknown-unknown` via `wasm-bindgen` for running PDF operations directly in the browser on `Uint8Array` buffers.

## Build

```sh
rustup target add wasm32-unknown-unknown
cd crates/pdq-wasm
wasm-pack build --target web --release
```

This generates `crates/pdq-wasm/pkg/` with `pdq_wasm.js`, `pdq_wasm_bg.wasm`, and TypeScript definitions (`pdq_wasm.d.ts`).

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
} from "./pkg/pdq_wasm.js";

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

## Browser verification

After building `pkg/` with `wasm-pack build --target web --release`, run the headless Chromium test harness:

```sh
node crates/pdq-wasm/tests/browser.mjs
```
