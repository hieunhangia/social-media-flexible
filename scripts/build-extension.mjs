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

const FIREFOX_GECKO_SETTINGS = Object.freeze({
  id: "social-media-flexible@local.dev",
  strict_min_version: "128.0",
});

export function buildManifestForTarget(baseManifest, target) {
  if (!baseManifest || typeof baseManifest !== "object") {
    throw new Error("baseManifest must be an object");
  }
  const manifest = structuredClone(baseManifest);

  if (target === "chromium") {
    manifest.background = {
      service_worker: "background.js",
      type: "module",
    };
    delete manifest.browser_specific_settings;
    return manifest;
  }

  if (target === "firefox") {
    manifest.background = {
      scripts: ["background.js"],
      type: "module",
    };
    manifest.browser_specific_settings = {
      gecko: { ...FIREFOX_GECKO_SETTINGS },
    };
    return manifest;
  }

  throw new Error(`Unsupported extension build target: ${target}`);
}

export function buildExtension({ srcDir = DEFAULT_SRC_DIR, outDir = DEFAULT_OUT_DIR } = {}) {
  const manifestPath = path.join(srcDir, "manifest.json");
  const baseManifest = JSON.parse(readFileSync(manifestPath, "utf8"));

  const runtimeFiles = readdirSync(srcDir)
    .filter((name) => {
      if (name === "manifest.json" || name.startsWith(".") || name.endsWith(".test.mjs")) {
        return false;
      }
      return statSync(path.join(srcDir, name)).isFile();
    })
    .sort();

  const targets = ["chromium", "firefox"];
  const dirs = {};

  for (const target of targets) {
    const targetDir = path.join(outDir, target);
    rmSync(targetDir, { recursive: true, force: true });
    mkdirSync(targetDir, { recursive: true });

    for (const file of runtimeFiles) {
      copyFileSync(path.join(srcDir, file), path.join(targetDir, file));
    }

    const manifest = buildManifestForTarget(baseManifest, target);
    writeFileSync(path.join(targetDir, "manifest.json"), `${JSON.stringify(manifest, null, 2)}\n`, "utf8");
    dirs[`${target}Dir`] = targetDir;
  }

  return {
    chromiumDir: dirs.chromiumDir,
    firefoxDir: dirs.firefoxDir,
    files: [...runtimeFiles, "manifest.json"],
  };
}

const isDirectRun =
  process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isDirectRun) {
  const result = buildExtension();
  console.log(
    `Built ${result.files.length} files for:\n- Chromium: ${result.chromiumDir}\n- Firefox:  ${result.firefoxDir}`,
  );
}
