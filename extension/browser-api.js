export const ext = globalThis.browser ?? globalThis.chrome;

const memoryFallback = new Map();

export async function getActiveTab() {
  const tabs = await ext.tabs.query({ active: true, currentWindow: true });
  return Array.isArray(tabs) && tabs.length > 0 ? tabs[0] : null;
}

export async function sessionGet(key) {
  if (ext.storage?.session?.get) {
    const result = await ext.storage.session.get(key);
    return result?.[key];
  }
  return memoryFallback.get(key);
}

export async function sessionSet(entries) {
  if (!entries || typeof entries !== "object") {
    return;
  }
  if (ext.storage?.session?.set) {
    await ext.storage.session.set(entries);
    return;
  }
  for (const [key, value] of Object.entries(entries)) {
    memoryFallback.set(key, value);
  }
}

export async function sessionRemove(key) {
  if (ext.storage?.session?.remove) {
    await ext.storage.session.remove(key);
    return;
  }
  memoryFallback.delete(key);
}
