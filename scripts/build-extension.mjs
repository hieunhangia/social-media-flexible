import {
  copyFileSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const DEFAULT_SRC_DIR = path.resolve(SCRIPT_DIR, "../extension");
const DEFAULT_OUT_DIR = path.resolve(SCRIPT_DIR, "../dist");

export function buildExtension({ srcDir = DEFAULT_SRC_DIR, outDir = DEFAULT_OUT_DIR } = {}) {
  const manifestPath = path.join(srcDir, "manifest.json");
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
  if (!manifest || typeof manifest !== "object") {
    throw new Error("manifest.json must be an object");
  }

  const runtimeFiles = readdirSync(srcDir)
    .filter((name) => {
      if (name === "manifest.json" || name.startsWith(".") || name.endsWith(".test.mjs")) {
        return false;
      }
      return statSync(path.join(srcDir, name)).isFile();
    })
    .sort();

  const chromiumDir = path.join(outDir, "chromium");
  rmSync(chromiumDir, { recursive: true, force: true });
  mkdirSync(chromiumDir, { recursive: true });

  for (const file of runtimeFiles) {
    copyFileSync(path.join(srcDir, file), path.join(chromiumDir, file));
  }

  writeFileSync(path.join(chromiumDir, "manifest.json"), `${JSON.stringify(manifest, null, 2)}\n`, "utf8");

  return {
    chromiumDir,
    files: [...runtimeFiles, "manifest.json"],
  };
}

const isDirectRun =
  process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isDirectRun) {
  const result = buildExtension();
  console.log(`Built ${result.files.length} files for Chrome: ${result.chromiumDir}`);
}
