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
  const MANIFEST_MSG_SOURCE = "smf-manifest-hook";
  const MANIFEST_READY_SOURCE = "smf-manifest-ready";

  (async () => {
    const [{ ext }, shared, parser] = await Promise.all([
      import(bootstrapExt.runtime.getURL("browser-api.js")),
      import(bootstrapExt.runtime.getURL("shared.js")),
      import(bootstrapExt.runtime.getURL("capture-parser.js")),
    ]);

    const { computeRouteKey, computeVideoQualityP, detectPlatform, isHttpUrl, isOwnAppUrl } = shared;
    if (isOwnAppUrl(location.href)) {
      return;
    }

    const { extractMediaFromJsonText } = parser;

    let lastRouteKey = computeRouteKey(location.href);
    const reportedDomMeta = new Map();
    let lastPlayerVideoDims = { width: 0, height: 0, duration: 0 };

    function syncRouteState() {
      const nextRouteKey = computeRouteKey(location.href);
      if (nextRouteKey !== lastRouteKey) {
        lastRouteKey = nextRouteKey;
        reportedDomMeta.clear();
        lastPlayerVideoDims = { width: 0, height: 0, duration: 0 };
      }
    }

    function getPostOrigin() {
      const origin = window.location.origin;
      return !origin || origin === "null" ? "*" : origin;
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
      if (tag === "VIDEO" && (!isHttpUrl(src) || src.startsWith("blob:"))) {
        syncRouteState();
        const width = el.videoWidth || 0;
        const height = el.videoHeight || 0;
        const duration = Number.isFinite(el.duration) && el.duration > 0 ? el.duration : 0;
        if (computeVideoQualityP(width, height) > 0) {
          if (
            lastPlayerVideoDims.width !== width ||
            lastPlayerVideoDims.height !== height ||
            Math.abs(lastPlayerVideoDims.duration - duration) >= 1
          ) {
            lastPlayerVideoDims = { width, height, duration };
            void ext.runtime
              .sendMessage({
                action: "REPORT_PLAYER_VIDEO_DIMS",
                width,
                height,
                duration_sec: duration,
                frameUrl: location.href,
              })
              .catch(() => {
                // Ignore when background worker is unavailable or extension reloaded.
              });
          }
        }
        return;
      }
      if (!isHttpUrl(src) || isOwnAppUrl(src)) {
        return;
      }

      const mediaKind = tag === "AUDIO" ? "audio" : "video";
      const width = tag === "VIDEO" ? el.videoWidth || 0 : 0;
      const height = tag === "VIDEO" ? el.videoHeight || 0 : 0;
      const duration = Number.isFinite(el.duration) && el.duration > 0 ? el.duration : 0;

      syncRouteState();
      const prev = reportedDomMeta.get(src);
      if (
        prev &&
        prev.width === width &&
        prev.height === height &&
        Math.abs(prev.duration - duration) < 0.5
      ) {
        return;
      }
      reportedDomMeta.set(src, { width, height, duration });

      const isHls = /\.m3u8(\?|$)/i.test(src);
      const isDash = /\.mpd(\?|$)/i.test(src);
      const isManifest = isHls || isDash;
      const qualityP = computeVideoQualityP(width, height);

      reportPageMedia([
        {
          media_kind: mediaKind,
          delivery: isManifest ? "manifest_ffmpeg" : "direct_http",
          stream_type: isDash ? "dash" : isHls ? "hls" : "direct",
          url: src,
          audio_url: null,
          width,
          height,
          duration_sec: duration,
          bitrate_kbps: 0,
          quality_source: qualityP > 0 ? "metadata" : "",
          size_bytes: 0,
          mime_type: null,
          label: isDash
            ? "DASH Stream (.mpd)"
            : isHls
              ? "HLS Stream (.m3u8)"
              : qualityP > 0
                ? `${qualityP}p Video`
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

    document.addEventListener(
      "resize",
      (event) => {
        inspectMediaElementSrc(event.target);
      },
      true,
    );

    document.addEventListener(
      "loadeddata",
      (event) => {
        inspectMediaElementSrc(event.target);
      },
      true,
    );

    document.addEventListener(
      "playing",
      (event) => {
        inspectMediaElementSrc(event.target);
      },
      true,
    );

    const existingMedia = document.querySelectorAll("video, audio");
    for (let i = 0; i < existingMedia.length; i += 1) {
      inspectMediaElementSrc(existingMedia[i]);
    }

    window.addEventListener("message", (event) => {
      if (event.source !== window || event.data?.source !== MANIFEST_MSG_SOURCE) {
        return;
      }
      if (typeof event.data.text !== "string" || event.data.text.length <= 6) {
        return;
      }
      void ext.runtime
        .sendMessage({
          action: "REPORT_MANIFEST_TEXT",
          requestUrl: typeof event.data.requestUrl === "string" ? event.data.requestUrl : "",
          responseUrl: typeof event.data.responseUrl === "string" ? event.data.responseUrl : "",
          text: event.data.text,
        })
        .catch(() => {
          // Ignore when background worker is unavailable or extension reloaded.
        });
    });
    window.postMessage({ source: MANIFEST_READY_SOURCE }, getPostOrigin());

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
