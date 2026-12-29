import { ext } from "./browser-api.js";

const statusEl = document.getElementById("status");
if (statusEl) {
  const manifest = ext.runtime.getManifest();
  statusEl.textContent = `Companion v${manifest.version} initialized.`;
}
