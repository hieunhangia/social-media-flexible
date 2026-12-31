(() => {
  if (window.__SMF_MANIFEST_HOOK_INSTALLED__) {
    return;
  }
  window.__SMF_MANIFEST_HOOK_INSTALLED__ = true;

  const MSG_SOURCE = "smf-manifest-hook";
  const READY_SOURCE = "smf-manifest-ready";
  const MAX_MANIFEST_LEN = 512 * 1024;
  const MAX_BUFFERED = 25;

  const NON_MANIFEST_MIME_PREFIXES = [
    "image/",
    "font/",
    "video/",
    "text/html",
    "text/css",
    "application/javascript",
    "text/javascript",
    "application/json",
    "application/wasm",
    "audio/mpeg",
    "audio/mp4",
    "audio/ogg",
    "audio/webm",
    "audio/aac",
    "audio/flac",
    "audio/wav",
  ];

  const NON_MANIFEST_EXTENSIONS = [
    ".ts",
    ".m4s",
    ".mp4",
    ".webm",
    ".mp3",
    ".m4a",
    ".jpg",
    ".jpeg",
    ".png",
    ".webp",
    ".gif",
    ".svg",
    ".woff",
    ".woff2",
    ".css",
    ".js",
    ".json",
    ".vtt",
  ];

  const PREFIX_EXTM3U = [0x23, 0x45, 0x58, 0x54, 0x4d, 0x33, 0x55]; // #EXTM3U
  const PREFIX_MPD = [0x3c, 0x4d, 0x50, 0x44]; // <MPD
  const PREFIX_XML = [0x3c, 0x3f, 0x78, 0x6d, 0x6c]; // <?xml

  let contentReady = false;
  let bufferedPayloads = [];

  function resolveUrl(raw) {
    if (typeof raw !== "string" || !raw.trim()) {
      return "";
    }
    try {
      return new URL(raw.trim(), window.location.href).toString();
    } catch {
      return raw.trim();
    }
  }

  function getPostOrigin() {
    try {
      const origin = window.location.origin;
      return !origin || origin === "null" ? "*" : origin;
    } catch {
      return "*";
    }
  }

  function looksLikeManifestText(text) {
    if (typeof text !== "string" || text.length <= 6 || text.length > MAX_MANIFEST_LEN) {
      return false;
    }
    const head = text.slice(0, 256).replace(/^\uFEFF/, "").trimStart();
    if (head.startsWith("#EXTM3U") || head.startsWith("<MPD")) {
      return true;
    }
    if (head.startsWith("<?xml") && text.slice(0, 1024).includes("<MPD")) {
      return true;
    }
    return false;
  }

  function matchesBytesAt(bytes, offset, pattern) {
    if (offset + pattern.length > bytes.length) {
      return false;
    }
    for (let i = 0; i < pattern.length; i += 1) {
      if (bytes[offset + i] !== pattern[i]) {
        return false;
      }
    }
    return true;
  }

  function extractManifestFromArrayBuffer(buf) {
    if (!(buf instanceof ArrayBuffer) || buf.byteLength <= 6 || buf.byteLength > MAX_MANIFEST_LEN) {
      return "";
    }
    const bytes = new Uint8Array(buf);
    let pos = 0;
    if (bytes.length >= 3 && bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) {
      pos = 3;
    }
    const limit = Math.min(bytes.length, pos + 64);
    while (pos < limit && bytes[pos] <= 0x20) {
      pos += 1;
    }
    if (
      !matchesBytesAt(bytes, pos, PREFIX_EXTM3U) &&
      !matchesBytesAt(bytes, pos, PREFIX_MPD) &&
      !matchesBytesAt(bytes, pos, PREFIX_XML)
    ) {
      return "";
    }
    try {
      const text = new TextDecoder("utf-8").decode(bytes);
      return looksLikeManifestText(text) ? text : "";
    } catch {
      return "";
    }
  }

  function shouldSkipFetchUrlOrMime(reqUrl, contentType, contentLength) {
    if (Number.isFinite(contentLength) && contentLength > MAX_MANIFEST_LEN) {
      return true;
    }
    const ct = (contentType || "").toLowerCase();
    const isManifestMime = ct.includes("mpegurl") || ct.includes("dash+xml");
    if (isManifestMime) {
      return false;
    }
    for (let i = 0; i < NON_MANIFEST_MIME_PREFIXES.length; i += 1) {
      if (ct.startsWith(NON_MANIFEST_MIME_PREFIXES[i])) {
        return true;
      }
    }
    if (typeof reqUrl === "string" && reqUrl) {
      const pathOnly = reqUrl.toLowerCase().split(/[?#]/, 1)[0];
      for (let i = 0; i < NON_MANIFEST_EXTENSIONS.length; i += 1) {
        if (pathOnly.endsWith(NON_MANIFEST_EXTENSIONS[i])) {
          return true;
        }
      }
    }
    return false;
  }

  function postPayload(payload) {
    try {
      window.postMessage(payload, getPostOrigin());
    } catch {
      // Ignore postMessage failures on restricted origins.
    }
  }

  function emitPayload(requestUrl, responseUrl, text) {
    if (!looksLikeManifestText(text)) {
      return;
    }
    const payload = {
      source: MSG_SOURCE,
      requestUrl: resolveUrl(requestUrl),
      responseUrl: resolveUrl(responseUrl || requestUrl),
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
    window.fetch = function smfManifestWrappedFetch(input) {
      let reqUrl = "";
      try {
        reqUrl = getRequestUrl(input);
      } catch {
        reqUrl = "";
      }

      const fetchPromise = origFetch.apply(this, arguments);
      try {
        if (fetchPromise && typeof fetchPromise.then === "function") {
          fetchPromise.then(
            (res) => {
              try {
                if (!res || !res.ok || typeof res.clone !== "function") {
                  return;
                }
                const ct = res.headers && typeof res.headers.get === "function"
                  ? res.headers.get("content-type") || ""
                  : "";
                const rawLen = res.headers && typeof res.headers.get === "function"
                  ? res.headers.get("content-length") || ""
                  : "";
                const cl = rawLen ? Number(rawLen) : 0;
                const finalUrl = res.url || reqUrl;
                if (shouldSkipFetchUrlOrMime(finalUrl || reqUrl, ct, cl)) {
                  return;
                }
                const cloned = res.clone();
                if (!cloned || typeof cloned.text !== "function") {
                  return;
                }
                cloned.text().then(
                  (text) => emitPayload(reqUrl, finalUrl, text),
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
      xhrProto.open = function smfManifestWrappedOpen(_method, url) {
        try {
          xhrUrls.set(this, resolveUrl(typeof url === "string" ? url : String(url || "")));
        } catch {
          // Ignore tracking failures.
        }
        return origOpen.apply(this, arguments);
      };

      xhrProto.send = function smfManifestWrappedSend() {
        try {
          if (!xhrBound.has(this)) {
            xhrBound.add(this);
            this.addEventListener("load", function onSmfManifestXhrLoad() {
              try {
                if (this.status < 200 || this.status >= 300) {
                  return;
                }
                const reqUrl = xhrUrls.get(this) || "";
                const resUrl = resolveUrl(this.responseURL || reqUrl);
                if (this.responseType === "" || this.responseType === "text") {
                  const text = this.responseText;
                  if (looksLikeManifestText(text)) {
                    emitPayload(reqUrl, resUrl, text);
                  }
                } else if (this.responseType === "arraybuffer") {
                  const text = extractManifestFromArrayBuffer(this.response);
                  if (text) {
                    emitPayload(reqUrl, resUrl, text);
                  }
                }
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
  });
})();
