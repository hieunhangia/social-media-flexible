export const ext = globalThis.browser ?? globalThis.chrome;

export async function getActiveTab() {
  const tabs = await ext.tabs.query({ active: true, currentWindow: true });
  return Array.isArray(tabs) && tabs.length > 0 ? tabs[0] : null;
}

export async function sessionGet(key) {
  const result = await ext.storage.session.get(key);
  return result?.[key];
}

export async function sessionSet(entries) {
  if (!entries || typeof entries !== "object") {
    return;
  }
  await ext.storage.session.set(entries);
}

export async function sessionRemove(key) {
  await ext.storage.session.remove(key);
}
