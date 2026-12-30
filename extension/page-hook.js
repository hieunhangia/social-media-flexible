(() => {
  if (window.__FSDL_HOOK_INSTALLED__) {
    return;
  }
  window.__FSDL_HOOK_INSTALLED__ = true;

  const MSG_SOURCE = "fsdl-page-hook";
  const READY_SOURCE = "fsdl-content-ready";
  const MAX_TEXT_LEN = 1500000;
  const MAX_BUFFERED = 30;

  let contentReady = false;
  let bufferedPayloads = [];

  const INTERESTING_URL_TOKENS = [
    "/graphql",
    "/api/",
    "story",
    "reel",
    "feed",
    "item",
    "post",
    "comment",
    "media",
    "video",
    "photo",
  ];

  const BINARY_EXTENSIONS = [
    ".mp4",
    ".m4a",
    ".jpg",
    ".jpeg",
    ".png",
    ".webp",
    ".woff2",
    ".css",
    ".js",
  ];

  const INTERESTING_TEXT_TOKENS = [
    "fbcdn",
    "cdninstagram",
    "tiktokcdn",
    "playable_url",
    "browser_native_",
    "dash_manifest",
    "dash_manifests",
    "videoDeliveryResponseFragment",
    "progressive_urls",
    "video_versions",
    "image_versions2",
    "display_resources",
    "display_url",
    "video_url",
    "bitrateInfo",
    "playAddr",
    "imagePost",
  ];

  function looksInterestingUrl(url) {
    if (typeof url !== "string" || !url) {
      return false;
    }
    const lower = url.toLowerCase();
    const pathOnly = lower.split(/[?#]/, 1)[0];
    for (let i = 0; i < BINARY_EXTENSIONS.length; i += 1) {
      if (pathOnly.endsWith(BINARY_EXTENSIONS[i])) {
        return false;
      }
    }
    for (let i = 0; i < INTERESTING_URL_TOKENS.length; i += 1) {
      if (lower.includes(INTERESTING_URL_TOKENS[i])) {
        return true;
      }
    }
    return false;
  }

  function looksInterestingText(text) {
    if (typeof text !== "string" || text.length === 0 || text.length > MAX_TEXT_LEN) {
      return false;
    }
    for (let i = 0; i < INTERESTING_TEXT_TOKENS.length; i += 1) {
      if (text.includes(INTERESTING_TEXT_TOKENS[i])) {
        return true;
      }
    }
    return false;
  }

  function postPayload(payload) {
    try {
      window.postMessage(payload, window.location.origin);
    } catch {
      // Ignore postMessage failures on restricted origins.
    }
  }

  function emitPayload(reqUrl, text) {
    if (!looksInterestingText(text)) {
      return;
    }
    const payload = {
      source: MSG_SOURCE,
      url: typeof reqUrl === "string" ? reqUrl : String(reqUrl || ""),
      text,
    };
    if (!contentReady) {
      bufferedPayloads.push(payload);
      if (bufferedPayloads.length > MAX_BUFFERED) {
        bufferedPayloads.shift();
      }
      return;
    }
    postPayload(payload);
  }

  function getRequestUrl(input) {
    if (typeof input === "string") {
      return input;
    }
    if (input && typeof input.url === "string") {
      return input.url;
    }
    if (input && typeof input.href === "string") {
      return input.href;
    }
    return "";
  }

  if (typeof window.fetch === "function") {
    const origFetch = window.fetch;
    window.fetch = function fsdlWrappedFetch(input) {
      let reqUrl = "";
      try {
        reqUrl = getRequestUrl(input);
      } catch {
        reqUrl = "";
      }

      const fetchPromise = origFetch.apply(this, arguments);
      try {
        if (looksInterestingUrl(reqUrl) && fetchPromise && typeof fetchPromise.then === "function") {
          fetchPromise.then(
            (res) => {
              try {
                if (!res || !res.ok) {
                  return;
                }
                const ct = ((res.headers && res.headers.get("content-type")) || "").toLowerCase();
                if (!ct.includes("json") && !ct.includes("text") && !ct.includes("javascript")) {
                  return;
                }
                const cloned = res.clone();
                cloned.text().then(
                  (text) => emitPayload(reqUrl, text),
                  () => {},
                );
              } catch {
                // Never interfere with host page fetch response.
              }
            },
            () => {},
          );
        }
      } catch {
        // Never disrupt host page fetch call.
      }
      return fetchPromise;
    };
  }

  if (typeof window.XMLHttpRequest === "function" && window.XMLHttpRequest.prototype) {
    const xhrProto = window.XMLHttpRequest.prototype;
    const xhrUrls = new WeakMap();
    const xhrBound = new WeakSet();
    const origOpen = xhrProto.open;
    const origSend = xhrProto.send;

    if (typeof origOpen === "function" && typeof origSend === "function") {
      xhrProto.open = function fsdlWrappedOpen(_method, url) {
        try {
          xhrUrls.set(this, typeof url === "string" ? url : String(url || ""));
        } catch {
          // Ignore tracking failures.
        }
        return origOpen.apply(this, arguments);
      };

      xhrProto.send = function fsdlWrappedSend() {
        try {
          if (!xhrBound.has(this)) {
            xhrBound.add(this);
            this.addEventListener("load", function onFsdlXhrLoad() {
              try {
                const reqUrl = xhrUrls.get(this) || "";
                if (!looksInterestingUrl(reqUrl)) {
                  return;
                }
                if (this.status < 200 || this.status >= 300) {
                  return;
                }
                if (this.responseType !== "" && this.responseType !== "text") {
                  return;
                }
                emitPayload(reqUrl, this.responseText);
              } catch {
                // Ignore response reading errors.
              }
            });
          }
        } catch {
          // Never disrupt host page XHR.
        }
        return origSend.apply(this, arguments);
      };
    }
  }

  const seenScripts = new WeakSet();

  function scanScriptTags() {
    try {
      const scripts = document.querySelectorAll(
        'script[type="application/json"], script#__UNIVERSAL_DATA_FOR_REHYDRATION__, script#SIGI_STATE',
      );
      const pageUrl = window.location.href;
      for (let i = 0; i < scripts.length; i += 1) {
        const el = scripts[i];
        if (!el || seenScripts.has(el)) {
          continue;
        }
        seenScripts.add(el);
        emitPayload(pageUrl, el.textContent || "");
      }
    } catch {
      // Ignore DOM scan errors.
    }
  }

  window.addEventListener("message", (event) => {
    if (event.source !== window || event.data?.source !== READY_SOURCE) {
      return;
    }
    if (!contentReady) {
      contentReady = true;
      const pending = bufferedPayloads;
      bufferedPayloads = [];
      for (let i = 0; i < pending.length; i += 1) {
        postPayload(pending[i]);
      }
    }
    scanScriptTags();
  });

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", scanScriptTags, { once: true });
  } else {
    scanScriptTags();
  }
  window.setTimeout(scanScriptTags, 1500);
})();
