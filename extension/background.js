import { ext, sessionGet, sessionRemove, sessionSet } from "./browser-api.js";
import {
  extractHlsVariantQualities,
  needsQualityProbe,
  parseDashManifestQuality,
  parseHlsManifestQuality,
  probeMediaQuality,
} from "./media-quality.js";
import {
  classifyNetworkResponse,
  mergeMediaCandidates,
  normalizeSniffedMediaUrl,
} from "./media-sniffer.js";
import {
  TAB_STORE_PREFIX,
  WEB_APP_ORIGIN,
  computeRouteKey,
  computeVideoQualityP,
  detectPlatformDomain,
  isAllowedRedirectUrl,
  isHttpUrl,
  isOwnAppUrl,
  isSupportedPlatformDomain,
  matchPlatformMediaUrl,
} from "./shared.js";

const PENDING_HEADER_TTL_MS = 60_000;
const PROBE_CACHE_TTL_MS = 10 * 60_000;
const PROBE_FAIL_TTL_MS = 15_000;
const MAX_PROBE_CACHE_SIZE = 250;
const MAX_PRE_PARSED_HLS = 100;
const MAX_CONCURRENT_PROBES = 3;
const REQUEST_FILTER = { urls: ["http://*/*", "https://*/*"] };

const pendingReqHeaders = new Map();
const tabQueues = new Map();
const tabRoutes = new Map();
const tabPlatformDomains = new Map();
const probeCache = new Map();
const preParsedHlsByUrl = new Map();
const tabPlayerVideoDims = new Map();
const pendingTabsByUrl = new Map();
const probeQueue = [];
let activeProbes = 0;

const PLATFORM_BADGES = Object.freeze({
  youtube: ["YT", "#dc2626"],
  facebook: ["FB", "#2563eb"],
  instagram: ["IG", "#db2777"],
  tiktok: ["TT", "#0891b2"],
});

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
    return { items: [], routeKey: tabRoutes.get(tabId) || "" };
  }
  return {
    items: Array.isArray(stored.items) ? stored.items : [],
    routeKey: typeof stored.routeKey === "string" ? stored.routeKey : "",
  };
}

async function saveTabState(tabId, state) {
  await sessionSet({
    [tabKey(tabId)]: {
      items: Array.isArray(state.items) ? state.items : [],
      routeKey: typeof state.routeKey === "string" ? state.routeKey : "",
    },
  });
}

function updateBadge(tabId, state, tabUrl = "") {
  if (!ext.action?.setBadgeText || !Number.isInteger(tabId) || tabId < 0) {
    return;
  }
  try {
    if (isHttpUrl(tabUrl) && isSupportedPlatformDomain(tabUrl)) {
      const matched = matchPlatformMediaUrl(tabUrl);
      if (matched && PLATFORM_BADGES[matched.platform]) {
        const [text, color] = PLATFORM_BADGES[matched.platform];
        ext.action.setBadgeText({ tabId, text });
        ext.action.setBadgeBackgroundColor({ tabId, color });
      } else {
        ext.action.setBadgeText({ tabId, text: "" });
      }
      return;
    }
    const count = Array.isArray(state?.items) ? state.items.length : 0;
    if (count > 0) {
      ext.action.setBadgeText({ tabId, text: count > 99 ? "99+" : String(count) });
      ext.action.setBadgeBackgroundColor({ tabId, color: "#2563eb" });
    } else {
      ext.action.setBadgeText({ tabId, text: "" });
    }
  } catch {
    // Ignore badge update failures for closed/restricted tabs.
  }
}

function pruneProbeCache() {
  if (probeCache.size <= MAX_PROBE_CACHE_SIZE) {
    return;
  }
  const now = Date.now();
  for (const [url, entry] of probeCache.entries()) {
    if (entry.status === "done" && now - entry.ts > PROBE_CACHE_TTL_MS) {
      probeCache.delete(url);
    }
  }
  while (probeCache.size > MAX_PROBE_CACHE_SIZE) {
    const oldestKey = probeCache.keys().next().value;
    if (oldestKey === undefined) {
      break;
    }
    probeCache.delete(oldestKey);
  }
}

function prunePreParsedHls() {
  while (preParsedHlsByUrl.size > MAX_PRE_PARSED_HLS) {
    const oldestKey = preParsedHlsByUrl.keys().next().value;
    if (oldestKey === undefined) {
      break;
    }
    preParsedHlsByUrl.delete(oldestKey);
  }
}

function storePreParsedHls(url, hls) {
  if (!url || !hls) {
    return;
  }
  preParsedHlsByUrl.set(url, { hls, ts: Date.now() });
  prunePreParsedHls();
}

function getProbeEntryTtl(entry) {
  return entry?.result ? PROBE_CACHE_TTL_MS : PROBE_FAIL_TTL_MS;
}

function safeOrigin(url) {
  if (!url) {
    return "";
  }
  try {
    return new URL(url).origin;
  } catch {
    return "";
  }
}

function applyProbeResultToItem(item, result) {
  if (!item || !result || typeof result !== "object") {
    return item;
  }
  const sizeBytes = Math.max(Number(item.size_bytes) || 0, Number(result.sizeBytes) || 0);
  const durationSec = Math.max(
    Number(item.duration_sec) || 0,
    Number(result.durationSec) || 0,
  );

  if (result.kind === "video" && computeVideoQualityP(result.width, result.height) > 0) {
    return {
      ...item,
      width: result.width,
      height: result.height,
      duration_sec: durationSec,
      size_bytes: sizeBytes,
      quality_source: "probe",
    };
  }

  if (result.kind === "audio" && result.bitrateKbps > 0) {
    let mediaKind = item.media_kind;
    let label = item.label;
    if (
      !item.audio_url &&
      !(Number(item.height) > 0) &&
      (item.delivery === "manifest_ffmpeg" || item.media_kind === "video")
    ) {
      mediaKind = "audio";
      if (label === "HLS Stream (.m3u8)") {
        label = "HLS Audio (.m3u8)";
      } else if (label === "DASH Stream (.mpd)") {
        label = "DASH Audio (.mpd)";
      }
    }
    return {
      ...item,
      media_kind: mediaKind,
      label,
      bitrate_kbps: result.bitrateKbps,
      duration_sec: durationSec,
      size_bytes: sizeBytes,
      quality_source: "probe",
    };
  }

  return item;
}

function pickPlayerDimsForItem(item, frameDimsMap) {
  if (!frameDimsMap || frameDimsMap.size === 0) {
    return null;
  }
  if (Number.isInteger(item.frame_id) && item.frame_id >= 0 && frameDimsMap.has(item.frame_id)) {
    return frameDimsMap.get(item.frame_id);
  }
  const refOrigin = safeOrigin(item.referer) || safeOrigin(item.origin);
  if (refOrigin) {
    for (const dims of frameDimsMap.values()) {
      if (dims && safeOrigin(dims.frameUrl) === refOrigin) {
        return dims;
      }
    }
  }
  if (frameDimsMap.size === 1) {
    return frameDimsMap.values().next().value || null;
  }
  return null;
}

function applyPlayerDimsFallbackToItems(items, frameDimsMap) {
  if (!Array.isArray(items) || items.length === 0 || !frameDimsMap || frameDimsMap.size === 0) {
    return items;
  }
  let changed = false;
  const next = items.map((item) => {
    if (
      !item ||
      item.media_kind !== "video" ||
      item.delivery !== "manifest_ffmpeg" ||
      (item.quality_source && item.quality_source !== "player")
    ) {
      return item;
    }
    const dims = pickPlayerDimsForItem(item, frameDimsMap);
    if (!dims || computeVideoQualityP(dims.width, dims.height) === 0) {
      return item;
    }
    if (
      item.quality_source === "player" &&
      item.width === dims.width &&
      item.height === dims.height
    ) {
      return item;
    }
    changed = true;
    return {
      ...item,
      width: dims.width,
      height: dims.height,
      duration_sec: Number(item.duration_sec) || Number(dims.durationSec) || 0,
      quality_source: "player",
    };
  });
  return changed ? next : items;
}

async function cacheProbeResultAndApplyToTab(tabId, updatesByUrl) {
  if (!(updatesByUrl instanceof Map) || updatesByUrl.size === 0) {
    return;
  }
  const now = Date.now();
  for (const [url, result] of updatesByUrl.entries()) {
    if (url && result) {
      probeCache.set(url, { status: "done", result, ts: now });
    }
  }
  pruneProbeCache();

  if (!Number.isInteger(tabId) || tabId < 0) {
    return;
  }
  await enqueueTabTask(tabId, async () => {
    const current = await loadTabState(tabId);
    if (!Array.isArray(current.items) || current.items.length === 0) {
      return;
    }
    let updatedAny = false;
    const nextItems = current.items.map((it) => {
      const result = updatesByUrl.get(it.url);
      if (!result) {
        return it;
      }
      const updated = applyProbeResultToItem(it, result);
      if (updated !== it) {
        updatedAny = true;
      }
      return updated;
    });
    if (updatedAny && JSON.stringify(nextItems) !== JSON.stringify(current.items)) {
      await saveTabState(tabId, { ...current, items: nextItems });
    }
  });
}

function registerPendingTab(url, tabId, routeKey) {
  let targets = pendingTabsByUrl.get(url);
  if (!targets) {
    targets = new Map();
    pendingTabsByUrl.set(url, targets);
  }
  targets.set(tabId, routeKey || "");
}

function drainProbeQueue() {
  while (activeProbes < MAX_CONCURRENT_PROBES && probeQueue.length > 0) {
    const task = probeQueue.shift();
    if (!task || !task.candidate?.url) {
      continue;
    }
    activeProbes += 1;
    const candidate = task.candidate;
    const url = candidate.url;

    (async () => {
      let result = null;
      const discoveredVariants = [];
      try {
        const preParsed = preParsedHlsByUrl.get(url)?.hls || null;
        result = await probeMediaQuality(candidate, {
          preParsedHls: preParsed,
          onVariantQualities: (variants) => {
            if (Array.isArray(variants)) {
              discoveredVariants.push(...variants);
            }
          },
        });
      } catch {
        result = null;
      } finally {
        activeProbes -= 1;
      }

      const now = Date.now();
      probeCache.set(url, { status: "done", result, ts: now });

      const variantUpdates = new Map();
      for (let i = 0; i < discoveredVariants.length; i += 1) {
        const v = discoveredVariants[i];
        const vNorm = normalizeSniffedMediaUrl(v.url);
        if (!vNorm) {
          continue;
        }
        const vRes = {
          kind: v.kind,
          width: v.width || 0,
          height: v.height || 0,
          bitrateKbps: v.bitrateKbps || 0,
          durationSec: 0,
          sizeBytes: 0,
        };
        probeCache.set(vNorm, { status: "done", result: vRes, ts: now });
        variantUpdates.set(vNorm, vRes);
      }
      pruneProbeCache();

      const targets = pendingTabsByUrl.get(url);
      pendingTabsByUrl.delete(url);

      if ((result || variantUpdates.size > 0) && targets && targets.size > 0) {
        for (const [targetTabId, expectedRouteKey] of targets.entries()) {
          void enqueueTabTask(targetTabId, async () => {
            const current = await loadTabState(targetTabId);
            if (expectedRouteKey && current.routeKey && current.routeKey !== expectedRouteKey) {
              return;
            }
            if (!Array.isArray(current.items) || current.items.length === 0) {
              return;
            }
            let updatedAny = false;
            const nextItems = current.items.map((it) => {
              const appliedResult =
                it.url === url && result ? result : variantUpdates.get(it.url) || null;
              if (!appliedResult) {
                return it;
              }
              const updated = applyProbeResultToItem(it, appliedResult);
              if (updated !== it) {
                updatedAny = true;
              }
              return updated;
            });
            if (updatedAny && JSON.stringify(nextItems) !== JSON.stringify(current.items)) {
              await saveTabState(targetTabId, { ...current, items: nextItems });
            }
          });
        }
      }

      drainProbeQueue();
    })();
  }
}

function scheduleProbesForTab(tabId, items, routeKey, forceUrls = null) {
  if (!Number.isInteger(tabId) || tabId < 0 || !Array.isArray(items) || items.length === 0) {
    return;
  }
  const now = Date.now();
  let enqueued = false;
  for (let i = 0; i < items.length; i += 1) {
    const item = items[i];
    if (!needsQualityProbe(item)) {
      continue;
    }
    const url = item.url;
    const isForced = Boolean(forceUrls && forceUrls.has(url));
    const cached = probeCache.get(url);
    if (cached && !isForced) {
      if (cached.status === "done" && now - cached.ts <= getProbeEntryTtl(cached)) {
        continue;
      }
      if (cached.status === "pending") {
        registerPendingTab(url, tabId, routeKey);
        continue;
      }
    } else if (cached && cached.status === "pending") {
      registerPendingTab(url, tabId, routeKey);
      continue;
    }
    probeCache.set(url, { status: "pending", result: null, ts: now });
    pruneProbeCache();
    registerPendingTab(url, tabId, routeKey);
    probeQueue.push({ candidate: item });
    enqueued = true;
  }
  if (enqueued) {
    drainProbeQueue();
  }
}

async function mergeIntoTab(
  tabId,
  incomingItems,
  pageUrl = "",
  isMainFrame = true,
) {
  return enqueueTabTask(tabId, async () => {
    const current = await loadTabState(tabId);
    const inferredRoute = isMainFrame && isHttpUrl(pageUrl) ? computeRouteKey(pageUrl) : "";
    const nextRouteKey = current.routeKey || tabRoutes.get(tabId) || inferredRoute;
    if (nextRouteKey) {
      tabRoutes.set(tabId, nextRouteKey);
    }
    const mergedItems =
      Array.isArray(incomingItems) && incomingItems.length > 0
        ? mergeMediaCandidates(current.items, incomingItems)
        : current.items;
    const now = Date.now();
    const withCachedProbes = mergedItems.map((item) => {
      const cached = probeCache.get(item.url);
      if (cached && cached.status === "done" && cached.result && now - cached.ts <= PROBE_CACHE_TTL_MS) {
        return applyProbeResultToItem(item, cached.result);
      }
      return item;
    });
    const nextItems = applyPlayerDimsFallbackToItems(
      withCachedProbes,
      tabPlayerVideoDims.get(tabId),
    );
    const changed =
      nextRouteKey !== current.routeKey ||
      nextItems.length !== current.items.length ||
      JSON.stringify(nextItems) !== JSON.stringify(current.items);

    const nextState = {
      items: nextItems,
      routeKey: nextRouteKey,
    };

    if (changed) {
      await saveTabState(tabId, nextState);
      updateBadge(tabId, nextState);
    }
    scheduleProbesForTab(tabId, nextState.items, nextState.routeKey);
    return nextState;
  });
}

async function clearTab(tabId) {
  return enqueueTabTask(tabId, async () => {
    const resolvedRouteKey = tabRoutes.get(tabId) || "";
    tabPlayerVideoDims.delete(tabId);
    await sessionRemove(tabKey(tabId));
    const emptyState = { items: [], routeKey: resolvedRouteKey };
    updateBadge(tabId, emptyState);
    return emptyState;
  });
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
        if (
          tabPlatformDomains.has(details.tabId) ||
          (pageUrl && (isOwnAppUrl(pageUrl) || isSupportedPlatformDomain(pageUrl))) ||
          isSupportedPlatformDomain(details.url)
        ) {
          return;
        }

        const classified = classifyNetworkResponse({
          url: details.url,
          statusCode: details.statusCode,
          responseHeaders: details.responseHeaders || [],
          requestHeaders: pending?.headers || [],
          pageUrl,
          frameId: details.frameId,
        });

        const isMainFrame = details.frameId === 0;
        if (classified.type === "media" && classified.candidate) {
          void mergeIntoTab(details.tabId, [classified.candidate], pageUrl, isMainFrame);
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

ext.tabs?.onRemoved?.addListener((tabId) => {
  tabRoutes.delete(tabId);
  tabPlatformDomains.delete(tabId);
  tabQueues.delete(tabId);
  tabPlayerVideoDims.delete(tabId);
  for (const [url, targets] of pendingTabsByUrl.entries()) {
    targets.delete(tabId);
    if (targets.size === 0) {
      pendingTabsByUrl.delete(url);
    }
  }
  void sessionRemove(tabKey(tabId));
});

ext.tabs?.onUpdated?.addListener((tabId, changeInfo, tab) => {
  if (!changeInfo) {
    return;
  }
  const url =
    typeof changeInfo.url === "string" && isHttpUrl(changeInfo.url)
      ? changeInfo.url
      : changeInfo.status === "complete" && typeof tab?.url === "string" && isHttpUrl(tab.url)
        ? tab.url
        : "";
  if (!url) {
    return;
  }
  const nextRoute = computeRouteKey(url);
  if (isSupportedPlatformDomain(url)) {
    tabPlatformDomains.set(tabId, detectPlatformDomain(url));
    void enqueueTabTask(tabId, async () => {
      tabRoutes.set(tabId, nextRoute);
      tabPlayerVideoDims.delete(tabId);
      await sessionRemove(tabKey(tabId));
      updateBadge(tabId, { items: [] }, url);
    });
    return;
  }
  tabPlatformDomains.delete(tabId);
  void enqueueTabTask(tabId, async () => {
    const cachedRoute = tabRoutes.get(tabId);
    const current = cachedRoute ? null : await loadTabState(tabId);
    const prevRoute = cachedRoute || current?.routeKey || "";
    if (prevRoute && prevRoute !== nextRoute) {
      tabRoutes.set(tabId, nextRoute);
      tabPlayerVideoDims.delete(tabId);
      await sessionRemove(tabKey(tabId));
      const emptyState = { items: [], routeKey: nextRoute };
      updateBadge(tabId, emptyState, url);
    } else {
      tabRoutes.set(tabId, nextRoute);
      const state = current || (await loadTabState(tabId));
      updateBadge(tabId, state, url);
    }
  });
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
      const pageUrl = sender?.tab?.url || "";
      if ((pageUrl && isSupportedPlatformDomain(pageUrl)) || tabPlatformDomains.has(targetTabId)) {
        return { ok: true, count: 0 };
      }
      const incoming = Array.isArray(msg.items) ? msg.items : [];
      const isMainFrame = (sender?.frameId ?? 0) === 0;
      const nextState = await mergeIntoTab(targetTabId, incoming, pageUrl, isMainFrame);
      return {
        ok: true,
        count: nextState.items.length,
      };
    }
    case "REPORT_MANIFEST_TEXT": {
      if (targetTabId < 0 || typeof msg.text !== "string" || msg.text.length <= 6) {
        return { ok: false };
      }
      const senderUrl = sender?.tab?.url || "";
      if ((senderUrl && isSupportedPlatformDomain(senderUrl)) || tabPlatformDomains.has(targetTabId)) {
        return { ok: true, count: 0 };
      }
      const baseUrl = isHttpUrl(msg.responseUrl) ? msg.responseUrl : msg.requestUrl || "";
      const reqNorm = isHttpUrl(msg.requestUrl) ? normalizeSniffedMediaUrl(msg.requestUrl) : "";
      const resNorm = isHttpUrl(msg.responseUrl) ? normalizeSniffedMediaUrl(msg.responseUrl) : reqNorm;
      const head = msg.text.slice(0, 256).replace(/^\uFEFF/, "").trimStart();

      if (head.startsWith("#EXTM3U")) {
        const hls = parseHlsManifestQuality(msg.text, baseUrl);
        const variants = extractHlsVariantQualities(msg.text, baseUrl);
        const updatesByUrl = new Map();

        for (let i = 0; i < variants.length; i += 1) {
          const v = variants[i];
          const vNorm = normalizeSniffedMediaUrl(v.url);
          if (vNorm) {
            updatesByUrl.set(vNorm, {
              kind: v.kind,
              width: v.width || 0,
              height: v.height || 0,
              bitrateKbps: v.bitrateKbps || 0,
              durationSec: 0,
              sizeBytes: 0,
            });
          }
        }

        if (hls) {
          const hasDirectQuality =
            (hls.kind === "video" && computeVideoQualityP(hls.width, hls.height) > 0) ||
            (hls.kind === "audio" && hls.bitrateKbps > 0);
          if (hasDirectQuality) {
            const directRes = {
              kind: hls.kind,
              width: hls.width || 0,
              height: hls.height || 0,
              bitrateKbps: hls.bitrateKbps || 0,
              durationSec: 0,
              sizeBytes: 0,
            };
            if (reqNorm) updatesByUrl.set(reqNorm, directRes);
            if (resNorm) updatesByUrl.set(resNorm, directRes);
          } else if (hls.initSegmentUrl || hls.firstSegmentUrl) {
            const forceUrls = new Set();
            if (reqNorm) {
              storePreParsedHls(reqNorm, hls);
              forceUrls.add(reqNorm);
            }
            if (resNorm) {
              storePreParsedHls(resNorm, hls);
              forceUrls.add(resNorm);
            }
            if (forceUrls.size > 0) {
              const state = await enqueueTabTask(targetTabId, () => loadTabState(targetTabId));
              scheduleProbesForTab(targetTabId, state.items, state.routeKey, forceUrls);
            }
          }
        }

        if (updatesByUrl.size > 0) {
          await cacheProbeResultAndApplyToTab(targetTabId, updatesByUrl);
        }
      } else if (head.startsWith("<MPD") || (head.startsWith("<?xml") && msg.text.slice(0, 1024).includes("<MPD"))) {
        const dash = parseDashManifestQuality(msg.text);
        if (
          dash &&
          ((dash.kind === "video" && computeVideoQualityP(dash.width, dash.height) > 0) ||
            (dash.kind === "audio" && dash.bitrateKbps > 0))
        ) {
          const updatesByUrl = new Map();
          const dashRes = {
            kind: dash.kind,
            width: dash.width || 0,
            height: dash.height || 0,
            bitrateKbps: dash.bitrateKbps || 0,
            durationSec: 0,
            sizeBytes: 0,
          };
          if (reqNorm) updatesByUrl.set(reqNorm, dashRes);
          if (resNorm) updatesByUrl.set(resNorm, dashRes);
          if (updatesByUrl.size > 0) {
            await cacheProbeResultAndApplyToTab(targetTabId, updatesByUrl);
          }
        }
      }
      return { ok: true };
    }
    case "REPORT_PLAYER_VIDEO_DIMS": {
      if (targetTabId < 0 || computeVideoQualityP(msg.width, msg.height) === 0) {
        return { ok: false };
      }
      const senderUrl = sender?.tab?.url || "";
      if ((senderUrl && isSupportedPlatformDomain(senderUrl)) || tabPlatformDomains.has(targetTabId)) {
        return { ok: true, count: 0 };
      }
      const frameId = Number.isInteger(sender?.frameId) ? sender.frameId : -1;
      let frameDimsMap = tabPlayerVideoDims.get(targetTabId);
      if (!frameDimsMap) {
        frameDimsMap = new Map();
        tabPlayerVideoDims.set(targetTabId, frameDimsMap);
      }
      frameDimsMap.set(frameId, {
        width: Math.floor(Number(msg.width)),
        height: Math.floor(Number(msg.height)),
        durationSec: Number.isFinite(Number(msg.duration_sec)) && Number(msg.duration_sec) > 0
          ? Number(msg.duration_sec)
          : 0,
        frameUrl: typeof msg.frameUrl === "string" ? msg.frameUrl : sender?.url || "",
        ts: Date.now(),
      });
      await enqueueTabTask(targetTabId, async () => {
        const current = await loadTabState(targetTabId);
        const nextItems = applyPlayerDimsFallbackToItems(current.items, frameDimsMap);
        if (nextItems !== current.items && JSON.stringify(nextItems) !== JSON.stringify(current.items)) {
          await saveTabState(targetTabId, { ...current, items: nextItems });
        }
      });
      return { ok: true };
    }
    case "GET_TAB_MEDIA": {
      if (targetTabId < 0) {
        return { ok: true, items: [] };
      }
      const tabUrl = typeof msg.tabUrl === "string" ? msg.tabUrl : "";
      if (isHttpUrl(tabUrl) && isSupportedPlatformDomain(tabUrl)) {
        tabPlatformDomains.set(targetTabId, detectPlatformDomain(tabUrl));
        updateBadge(targetTabId, { items: [] }, tabUrl);
        return { ok: true, items: [] };
      }
      const state = await enqueueTabTask(targetTabId, () => loadTabState(targetTabId));
      scheduleProbesForTab(targetTabId, state.items, state.routeKey);
      return {
        ok: true,
        items: state.items,
      };
    }
    case "CLEAR_TAB_MEDIA": {
      if (targetTabId < 0) {
        return { ok: true };
      }
      await clearTab(targetTabId);
      return { ok: true };
    }
    case "OPEN_WEB_URL": {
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
