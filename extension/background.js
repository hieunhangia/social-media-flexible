import { ext, sessionGet, sessionRemove, sessionSet } from "./browser-api.js";
import { classifyNetworkResponse, mergeMediaCandidates } from "./media-sniffer.js";
import {
  WEB_APP_ORIGIN,
  buildCaptureRedirectUrl,
  computeRouteKey,
  isAllowedRedirectUrl,
  isHttpUrl,
  isOwnAppUrl,
} from "./shared.js";

const CONTEXT_MENU_ID = "smf-open-capture";
const TAB_STORE_PREFIX = "smf_tab_";
const PENDING_HEADER_TTL_MS = 60_000;
const REQUEST_FILTER = { urls: ["http://*/*", "https://*/*"] };

const pendingReqHeaders = new Map();
const tabQueues = new Map();
const tabRoutes = new Map();

function tabKey(tabId) {
  return `${TAB_STORE_PREFIX}${tabId}`;
}

function enqueueTabTask(tabId, task) {
  const prev = tabQueues.get(tabId) || Promise.resolve();
  const next = prev.then(task, task).finally(() => {
    if (tabQueues.get(tabId) === next) {
      tabQueues.delete(tabId);
    }
  });
  tabQueues.set(tabId, next);
  return next;
}

function prunePendingHeaders() {
  if (pendingReqHeaders.size < 200) {
    return;
  }
  const cutoff = Date.now() - PENDING_HEADER_TTL_MS;
  for (const [reqId, entry] of pendingReqHeaders.entries()) {
    if (!entry || entry.ts < cutoff) {
      pendingReqHeaders.delete(reqId);
    }
  }
}

async function loadTabState(tabId) {
  const stored = await sessionGet(tabKey(tabId));
  if (!stored || typeof stored !== "object") {
    return { items: [], youtubeDetected: false, routeKey: tabRoutes.get(tabId) || "" };
  }
  return {
    items: Array.isArray(stored.items) ? stored.items : [],
    youtubeDetected: Boolean(stored.youtubeDetected),
    routeKey: typeof stored.routeKey === "string" ? stored.routeKey : "",
  };
}

async function saveTabState(tabId, state) {
  await sessionSet({
    [tabKey(tabId)]: {
      items: Array.isArray(state.items) ? state.items : [],
      youtubeDetected: Boolean(state.youtubeDetected),
      routeKey: typeof state.routeKey === "string" ? state.routeKey : "",
    },
  });
}

function updateBadge(tabId, state) {
  if (!ext.action?.setBadgeText || !Number.isInteger(tabId) || tabId < 0) {
    return;
  }
  try {
    const count = Array.isArray(state.items) ? state.items.length : 0;
    if (count > 0) {
      ext.action.setBadgeText({ tabId, text: count > 99 ? "99+" : String(count) });
      ext.action.setBadgeBackgroundColor({ tabId, color: "#2563eb" });
    } else if (state.youtubeDetected) {
      ext.action.setBadgeText({ tabId, text: "YT" });
      ext.action.setBadgeBackgroundColor({ tabId, color: "#dc2626" });
    } else {
      ext.action.setBadgeText({ tabId, text: "" });
    }
  } catch {
    // Ignore badge update failures for closed/restricted tabs.
  }
}

async function notifyTab(tabId, state) {
  if (!ext.tabs?.sendMessage || !Number.isInteger(tabId) || tabId < 0) {
    return;
  }
  try {
    await ext.tabs.sendMessage(tabId, {
      action: "TAB_MEDIA_UPDATED",
      items: state.items,
      youtubeDetected: state.youtubeDetected,
    });
  } catch {
    // Tab may not have content script injected yet (e.g. chrome:// or loading).
  }
}

async function mergeIntoTab(tabId, incomingItems, youtubeDetectedFlag = false, pageUrl = "") {
  return enqueueTabTask(tabId, async () => {
    const current = await loadTabState(tabId);
    const inferredRoute = isHttpUrl(pageUrl) ? computeRouteKey(pageUrl) : "";
    const nextRouteKey = current.routeKey || tabRoutes.get(tabId) || inferredRoute;
    if (nextRouteKey) {
      tabRoutes.set(tabId, nextRouteKey);
    }
    const nextItems =
      Array.isArray(incomingItems) && incomingItems.length > 0
        ? mergeMediaCandidates(current.items, incomingItems)
        : current.items;
    const nextYoutube = current.youtubeDetected || Boolean(youtubeDetectedFlag);
    const changed =
      nextYoutube !== current.youtubeDetected ||
      nextRouteKey !== current.routeKey ||
      nextItems.length !== current.items.length ||
      JSON.stringify(nextItems) !== JSON.stringify(current.items);

    const nextState = {
      items: nextItems,
      youtubeDetected: nextYoutube,
      routeKey: nextRouteKey,
    };

    if (changed) {
      await saveTabState(tabId, nextState);
      updateBadge(tabId, nextState);
      void notifyTab(tabId, nextState);
    }
    return nextState;
  });
}

async function clearTab(tabId, nextRouteKey = "") {
  return enqueueTabTask(tabId, async () => {
    if (nextRouteKey) {
      tabRoutes.set(tabId, nextRouteKey);
    } else {
      tabRoutes.delete(tabId);
    }
    await sessionRemove(tabKey(tabId));
    const emptyState = { items: [], youtubeDetected: false, routeKey: nextRouteKey };
    updateBadge(tabId, emptyState);
    void notifyTab(tabId, emptyState);
    return emptyState;
  });
}

async function registerContextMenu() {
  if (!ext.contextMenus) {
    return;
  }
  try {
    await ext.contextMenus.removeAll();
    ext.contextMenus.create({
      id: CONTEXT_MENU_ID,
      title: "Mở trên social-media-flexible",
      contexts: ["page", "link", "image", "video", "audio"],
      documentUrlPatterns: ["http://*/*", "https://*/*"],
    });
  } catch {
    // Ignore context menu registration failures on restricted environments.
  }
}

function installWebRequestListeners() {
  if (!ext.webRequest) {
    return;
  }

  const sendHeadersExtra = ["requestHeaders"];
  if (ext.webRequest.OnSendHeadersOptions?.EXTRA_HEADERS) {
    sendHeadersExtra.push("extraHeaders");
  }

  if (ext.webRequest.onSendHeaders?.addListener) {
    ext.webRequest.onSendHeaders.addListener(
      (details) => {
        if (!details || details.tabId < 0 || !details.requestId) {
          return;
        }
        const safeHeaders = [];
        if (Array.isArray(details.requestHeaders)) {
          for (let i = 0; i < details.requestHeaders.length; i += 1) {
            const h = details.requestHeaders[i];
            if (!h || typeof h.name !== "string") {
              continue;
            }
            const lower = h.name.toLowerCase();
            if (lower === "referer" || lower === "origin") {
              safeHeaders.push({ name: h.name, value: h.value || "" });
            }
          }
        }
        if (safeHeaders.length > 0) {
          pendingReqHeaders.set(details.requestId, {
            headers: safeHeaders,
            ts: Date.now(),
          });
          prunePendingHeaders();
        }
      },
      REQUEST_FILTER,
      sendHeadersExtra,
    );
  }

  if (ext.webRequest.onResponseStarted?.addListener) {
    ext.webRequest.onResponseStarted.addListener(
      (details) => {
        if (!details || !Number.isInteger(details.tabId) || details.tabId < 0) {
          return;
        }
        const pending = pendingReqHeaders.get(details.requestId);
        pendingReqHeaders.delete(details.requestId);

        const pageUrl =
          isHttpUrl(details.documentUrl)
            ? details.documentUrl
            : isHttpUrl(details.initiator)
              ? details.initiator
              : "";
        if (pageUrl && isOwnAppUrl(pageUrl)) {
          return;
        }

        const classified = classifyNetworkResponse({
          url: details.url,
          statusCode: details.statusCode,
          responseHeaders: details.responseHeaders || [],
          requestHeaders: pending?.headers || [],
          pageUrl,
        });

        if (classified.type === "youtube_stream") {
          void mergeIntoTab(details.tabId, [], true, pageUrl);
        } else if (classified.type === "media" && classified.candidate) {
          void mergeIntoTab(details.tabId, [classified.candidate], false, pageUrl);
        }
      },
      REQUEST_FILTER,
      ["responseHeaders"],
    );
  }

  const cleanupReq = (details) => {
    if (details?.requestId) {
      pendingReqHeaders.delete(details.requestId);
    }
  };
  ext.webRequest.onCompleted?.addListener(cleanupReq, REQUEST_FILTER);
  ext.webRequest.onErrorOccurred?.addListener(cleanupReq, REQUEST_FILTER);
}

installWebRequestListeners();

ext.runtime.onInstalled.addListener(() => {
  void registerContextMenu();
});

ext.runtime.onStartup?.addListener(() => {
  void registerContextMenu();
});

ext.tabs?.onRemoved?.addListener((tabId) => {
  tabRoutes.delete(tabId);
  tabQueues.delete(tabId);
  void sessionRemove(tabKey(tabId));
});

ext.tabs?.onUpdated?.addListener((tabId, changeInfo) => {
  if (!changeInfo || typeof changeInfo.url !== "string" || !isHttpUrl(changeInfo.url)) {
    return;
  }
  const nextRoute = computeRouteKey(changeInfo.url);
  void enqueueTabTask(tabId, async () => {
    const cachedRoute = tabRoutes.get(tabId);
    const current = cachedRoute ? null : await loadTabState(tabId);
    const prevRoute = cachedRoute || current?.routeKey || "";
    if (prevRoute && prevRoute !== nextRoute) {
      tabRoutes.set(tabId, nextRoute);
      await sessionRemove(tabKey(tabId));
      const emptyState = { items: [], youtubeDetected: false, routeKey: nextRoute };
      updateBadge(tabId, emptyState);
      void notifyTab(tabId, emptyState);
    } else {
      tabRoutes.set(tabId, nextRoute);
    }
  });
});

ext.contextMenus?.onClicked?.addListener((info, tab) => {
  if (info.menuItemId !== CONTEXT_MENU_ID) {
    return;
  }
  const pageUrl = info.pageUrl || tab?.url || "";
  if (isOwnAppUrl(pageUrl)) {
    return;
  }

  let redirectUrl = "";
  try {
    if (
      (info.mediaType === "image" || info.mediaType === "video" || info.mediaType === "audio") &&
      isHttpUrl(info.srcUrl) &&
      isHttpUrl(pageUrl)
    ) {
      redirectUrl = buildCaptureRedirectUrl({
        sourceUrl: pageUrl,
        title: tab?.title || null,
        items: [
          {
            url: info.srcUrl,
            media_kind: info.mediaType,
            label:
              info.mediaType === "video"
                ? "Video"
                : info.mediaType === "audio"
                  ? "Audio"
                  : "Image",
            referer: pageUrl,
          },
        ],
      });
    } else {
      const targetUrl = isHttpUrl(info.linkUrl) ? info.linkUrl : pageUrl;
      if (!isHttpUrl(targetUrl) || isOwnAppUrl(targetUrl)) {
        return;
      }
      redirectUrl = buildCaptureRedirectUrl({
        sourceUrl: targetUrl,
        title: tab?.title || null,
        items: [],
      });
    }
  } catch {
    return;
  }

  if (redirectUrl && isAllowedRedirectUrl(redirectUrl)) {
    void ext.tabs.create({ url: redirectUrl });
  }
});

async function handleMessage(msg, sender) {
  if (!msg || typeof msg !== "object") {
    return { ok: false, error: "invalid message" };
  }

  const targetTabId = Number.isInteger(msg.tabId)
    ? msg.tabId
    : Number.isInteger(sender?.tab?.id)
      ? sender.tab.id
      : -1;

  switch (msg.action) {
    case "REPORT_PAGE_MEDIA": {
      if (targetTabId < 0) {
        return { ok: false, error: "missing tab id" };
      }
      const incoming = Array.isArray(msg.items) ? msg.items : [];
      const pageUrl = sender?.tab?.url || "";
      const nextState = await mergeIntoTab(targetTabId, incoming, false, pageUrl);
      return {
        ok: true,
        items: nextState.items,
        youtubeDetected: nextState.youtubeDetected,
      };
    }
    case "GET_TAB_MEDIA": {
      if (targetTabId < 0) {
        return { ok: true, items: [], youtubeDetected: false };
      }
      const state = await loadTabState(targetTabId);
      return {
        ok: true,
        items: state.items,
        youtubeDetected: state.youtubeDetected,
      };
    }
    case "CLEAR_TAB_MEDIA": {
      if (targetTabId < 0) {
        return { ok: true };
      }
      const routeKey = typeof msg.routeKey === "string" ? msg.routeKey : "";
      await clearTab(targetTabId, routeKey);
      return { ok: true };
    }
    case "OPEN_CAPTURE_URL": {
      if (!isAllowedRedirectUrl(msg.url)) {
        return { ok: false, error: "URL redirect không hợp lệ." };
      }
      await ext.tabs.create({ url: msg.url });
      return { ok: true };
    }
    case "OPEN_HOME": {
      await ext.tabs.create({ url: WEB_APP_ORIGIN });
      return { ok: true };
    }
    default:
      return { ok: false, error: "unknown action" };
  }
}

ext.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  (async () => {
    try {
      const response = await handleMessage(msg, sender);
      sendResponse(response);
    } catch (err) {
      sendResponse({
        ok: false,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  })();
  return true;
});
