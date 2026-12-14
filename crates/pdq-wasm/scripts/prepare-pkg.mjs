#!/usr/bin/env node
// Normalizes the wasm-pack output in crates/pdq-wasm/pkg/ for publishing to npm
// as @meistrari/pdq.
//
// Usage:
//   wasm-pack build crates/pdq-wasm --target web --release --no-gitignore
//   node crates/pdq-wasm/scripts/prepare-pkg.mjs [--expect-version <version>]

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const crateDir = path.resolve(__dirname, "..");
const repoRoot = path.resolve(crateDir, "..", "..");
const pkgDir = path.join(crateDir, "pkg");
const pkgJsonPath = path.join(pkgDir, "package.json");
const licenseSrc = path.join(repoRoot, "LICENSE");
const licenseDst = path.join(pkgDir, "LICENSE");

let expectVersion = null;
for (let i = 2; i < process.argv.length; i++) {
  if (process.argv[i] === "--expect-version") {
    expectVersion = process.argv[i + 1] ?? null;
    if (!expectVersion) {
      console.error("--expect-version requires a value");
      process.exit(1);
    }
    i++;
  } else {
    console.error(`Unknown argument: ${process.argv[i]}`);
    process.exit(1);
  }
}

if (!fs.existsSync(pkgJsonPath)) {
  console.error(
    `Missing ${pkgJsonPath}. Run "wasm-pack build crates/pdq-wasm --target web --release --no-gitignore" first.`,
  );
  process.exit(1);
}

const generated = JSON.parse(fs.readFileSync(pkgJsonPath, "utf8"));

if (!generated.version) {
  console.error("Generated package.json is missing a version field");
  process.exit(1);
}

if (expectVersion && generated.version !== expectVersion) {
  console.error(
    `Generated package.json version (${generated.version}) does not match expected version (${expectVersion})`,
  );
  process.exit(1);
}

fs.copyFileSync(licenseSrc, licenseDst);

const gitignorePath = path.join(pkgDir, ".gitignore");
if (fs.existsSync(gitignorePath)) {
  fs.unlinkSync(gitignorePath);
}

const files = [
  "pdq_wasm_bg.wasm",
  "pdq_wasm_bg.wasm.d.ts",
  "pdq_wasm.js",
  "pdq_wasm.d.ts",
  "README.md",
  "LICENSE",
];

const normalized = {
  name: "@meistrari/pdq",
  version: generated.version,
  description: generated.description || "WebAssembly bindings for pdq",
  type: "module",
  main: "pdq_wasm.js",
  module: "pdq_wasm.js",
  types: "pdq_wasm.d.ts",
  exports: {
    ".": {
      types: "./pdq_wasm.d.ts",
      import: "./pdq_wasm.js",
      default: "./pdq_wasm.js",
    },
    "./pdq_wasm_bg.wasm": "./pdq_wasm_bg.wasm",
  },
  files,
  sideEffects: false,
  keywords: [
    "pdf",
    "wasm",
    "webassembly",
    "browser",
    "split",
    "merge",
    "render",
    "optimize",
    "pdq",
  ],
  homepage: "https://github.com/meistrari/pdq#readme",
  repository: {
    type: "git",
    url: "git+https://github.com/meistrari/pdq.git",
    directory: "crates/pdq-wasm",
  },
  bugs: {
    url: "https://github.com/meistrari/pdq/issues",
  },
  license: generated.license || "Artistic-2.0",
  publishConfig: {
    access: "public",
  },
};

fs.writeFileSync(pkgJsonPath, `${JSON.stringify(normalized, null, 2)}\n`);

for (const file of files) {
  const fullPath = path.join(pkgDir, file);
  if (!fs.existsSync(fullPath)) {
    console.error(`Expected file missing from pkg/: ${file}`);
    process.exit(1);
  }
}

console.log(`Prepared ${normalized.name}@${normalized.version} in ${pkgDir}`);
