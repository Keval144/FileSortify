#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const pkg = `@keeval/filesortify-${process.platform}-${process.arch}`;
const binName = process.platform === "win32" ? "filesortify-tui.exe" : "filesortify-tui";

let binPath;
try {
  binPath = require.resolve(`${pkg}/bin/${binName}`);
} catch {
  console.error(
    `FileSortify does not ship a prebuilt TUI binary for ${process.platform}-${process.arch} (missing optional package ${pkg}).`
  );
  process.exit(1);
}

const result = spawnSync(binPath, process.argv.slice(2), { stdio: "inherit" });
process.exit(result.status ?? 1);
