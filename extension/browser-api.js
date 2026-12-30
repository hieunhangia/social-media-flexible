export const ext = globalThis.browser ?? globalThis.chrome;

export const isFirefox =
  typeof globalThis.browser !== "undefined" &&
  typeof globalThis.browser.runtime?.getBrowserInfo === "function";

export async function getActiveTab() {
  const tabs = await ext.tabs.query({ active: true, currentWindow: true });
  return Array.isArray(tabs) && tabs.length > 0 ? tabs[0] : null;
}

export async function getCookiesForDomain(domain, storeId) {
  const query = { domain };
  if (typeof storeId === "string" && storeId.length > 0) {
    query.storeId = storeId;
  }
  const cookies = await ext.cookies.getAll(query);
  return Array.isArray(cookies) ? cookies : [];
}
