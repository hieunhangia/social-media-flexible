(() => {
  if (window.__SMF_CONTENT_INSTALLED__) {
    return;
  }
  window.__SMF_CONTENT_INSTALLED__ = true;

  const bootstrapExt = globalThis.browser ?? globalThis.chrome;
  if (!bootstrapExt?.runtime?.getURL) {
    return;
  }

  const MSG_SOURCE = "smf-page-hook";
  const READY_SOURCE = "smf-content-ready";

  (async () => {
    const [{ ext }, shared, parser] = await Promise.all([
      import(bootstrapExt.runtime.getURL("browser-api.js")),
      import(bootstrapExt.runtime.getURL("shared.js")),
      import(bootstrapExt.runtime.getURL("capture-parser.js")),
    ]);

    const { computeRouteKey, detectPlatform, isHttpUrl, isOwnAppUrl } = shared;
    if (isOwnAppUrl(location.href)) {
      return;
    }

    const { extractMediaFromJsonText } = parser;

    let lastRouteKey = computeRouteKey(location.href);
    const reportedDomUrls = new Set();

    function syncRouteState() {
      const nextRouteKey = computeRouteKey(location.href);
      if (nextRouteKey !== lastRouteKey) {
        lastRouteKey = nextRouteKey;
        reportedDomUrls.clear();
      }
    }

    function reportPageMedia(items) {
      if (!Array.isArray(items) || items.length === 0) {
        return;
      }
      void ext.runtime
        .sendMessage({ action: "REPORT_PAGE_MEDIA", items })
        .catch(() => {
          // Ignore when background worker is unavailable or extension reloaded.
        });
    }

    function inspectMediaElementSrc(el) {
      if (!el || typeof el.tagName !== "string") {
        return;
      }
      const tag = el.tagName.toUpperCase();
      if (tag !== "VIDEO" && tag !== "AUDIO") {
        return;
      }
      const src = el.currentSrc || el.src || "";
      if (!isHttpUrl(src) || isOwnAppUrl(src)) {
        return;
      }

      syncRouteState();
      if (reportedDomUrls.has(src)) {
        return;
      }
      reportedDomUrls.add(src);

      const isHls = /\.m3u8(\?|$)/i.test(src);
      const isDash = /\.mpd(\?|$)/i.test(src);
      const isManifest = isHls || isDash;
      const mediaKind = tag === "AUDIO" ? "audio" : "video";
      const width = tag === "VIDEO" ? el.videoWidth || 0 : 0;
      const height = tag === "VIDEO" ? el.videoHeight || 0 : 0;

      reportPageMedia([
        {
          media_kind: mediaKind,
          delivery: isManifest ? "manifest_ffmpeg" : "direct_http",
          stream_type: isDash ? "dash" : isHls ? "hls" : "direct",
          url: src,
          audio_url: null,
          width,
          height,
          size_bytes: 0,
          mime_type: null,
          label: isDash
            ? "DASH Stream (.mpd)"
            : isHls
              ? "HLS Stream (.m3u8)"
              : height > 0
                ? `${height}p Video`
                : mediaKind === "audio"
                  ? "Audio"
                  : "Video",
          referer: location.href,
          qualityScore: isManifest ? 900_000 : mediaKind === "video" ? 720_000 : 520_000,
          source: "dom",
          detectedAt: Date.now(),
        },
      ]);
    }

    document.addEventListener(
      "loadedmetadata",
      (event) => {
        inspectMediaElementSrc(event.target);
      },
      true,
    );

    document.addEventListener(
      "play",
      (event) => {
        inspectMediaElementSrc(event.target);
      },
      true,
    );

    const existingMedia = document.querySelectorAll("video, audio");
    for (let i = 0; i < existingMedia.length; i += 1) {
      inspectMediaElementSrc(existingMedia[i]);
    }

    if (detectPlatform(location.href) !== "unknown") {
      window.addEventListener("message", (event) => {
        if (event.source !== window || event.data?.source !== MSG_SOURCE) {
          return;
        }
        if (typeof event.data.text !== "string") {
          return;
        }
        const currentPlatform = detectPlatform(location.href);
        if (currentPlatform === "unknown") {
          return;
        }
        const extracted = extractMediaFromJsonText(currentPlatform, event.data.text);
        if (extracted.length > 0) {
          const withReferer = extracted.map((item) => ({
            ...item,
            referer: item.referer || location.href,
          }));
          reportPageMedia(withReferer);
        }
      });
      window.postMessage({ source: READY_SOURCE }, window.location.origin);
    }
  })().catch(() => {
    // Gracefully fail without disrupting host page.
  });
})();
